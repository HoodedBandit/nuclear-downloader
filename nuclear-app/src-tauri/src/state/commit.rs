use super::data::StateData;
use super::reducers::{
    clear_pending_app_update, normalize_inspection, prune_live_operations, set_persistence_error,
};
use super::transition::Transition;
use super::{DownloadTerminalOutcome, FinalizationDurability, FinalizationReceipt, StateStore};
use crate::app_error::AppError;
use crate::journal::{now_ms, JournalStore};
use crate::models::{
    DownloadProgress, IntendedTerminalOutcome, OperationKind, OperationSnapshot, OperationState,
    PublishedOutput, StateDelta, UrlInspection,
};
use crate::outbox::DeltaBatch;
use futures_util::FutureExt;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use tokio::sync::OwnedMutexGuard;

struct AppliedFinalization {
    deltas: DeltaBatch,
    durability: FinalizationDurability,
    state: OperationState,
    error: Option<AppError>,
    published_output: Option<PublishedOutput>,
}

const FINALIZATION_RETRY_DELAYS_MS: &[u64] = &[250, 1_000];

impl StateStore {
    pub async fn finalize_operation(
        &self,
        id: &str,
        operation_state: OperationState,
        error: Option<AppError>,
    ) -> Result<DeltaBatch, AppError> {
        if !operation_state.is_terminal() {
            return Err(AppError::invalid(
                "Operation finalization requires a terminal state.",
            ));
        }
        let applied = self
            .finalize_operation_inner(id, operation_state, error, None, None)
            .await?;
        Ok(applied.deltas)
    }

    pub async fn complete_inspection(
        &self,
        id: &str,
        inspection: UrlInspection,
    ) -> Result<DeltaBatch, AppError> {
        let inspection = normalize_inspection(inspection)?;
        let inspection = self
            .inner
            .inspection_budget
            .lock()
            .map_err(|_| AppError::internal("The inspection retention budget is unavailable."))?
            .retain(inspection)?;
        let applied = self
            .finalize_operation_inner(id, OperationState::Completed, None, Some(inspection), None)
            .await?;
        Ok(applied.deltas)
    }

    pub async fn finalize_download(
        &self,
        operation_id: &str,
        outcome: DownloadTerminalOutcome,
    ) -> Result<FinalizationReceipt, AppError> {
        if self.operation_kind(operation_id) != Some(OperationKind::Download) {
            return Err(AppError::new(
                "invalid_download_operation",
                "Only a download operation may use download finalization.",
            ));
        }
        let (terminal_state, error, published_output) = match outcome {
            DownloadTerminalOutcome::Completed { filename } => (
                OperationState::Completed,
                None,
                filename.map(|path| PublishedOutput {
                    path,
                    recorded_at_ms: now_ms(),
                }),
            ),
            DownloadTerminalOutcome::Cancelled => (OperationState::Cancelled, None, None),
            DownloadTerminalOutcome::Failed(error) => (OperationState::Failed, Some(error), None),
        };
        let applied = self
            .finalize_operation_inner(operation_id, terminal_state, error, None, published_output)
            .await?;
        let progress = terminal_progress_from_finalization(operation_id, &applied);
        Ok(FinalizationReceipt {
            progress,
            durability: applied.durability,
        })
    }

    async fn finalize_operation_inner(
        &self,
        id: &str,
        operation_state: OperationState,
        error: Option<AppError>,
        inspection_result: Option<Arc<UrlInspection>>,
        published_output: Option<PublishedOutput>,
    ) -> Result<AppliedFinalization, AppError> {
        let mutation = self.inner.mutation_gate.clone().lock_owned().await;
        let (mut candidate, mut deltas, retention_now) = self.durable_candidate()?;
        if operation_state == OperationState::Completed
            && candidate
                .pending_app_update
                .as_ref()
                .is_some_and(|pending| pending.operation_id == id)
        {
            return Err(AppError::new(
                "app_update_reconciliation_required",
                "An installer handoff can complete only after the installed version is verified on restart.",
            ));
        }
        let now = now_ms();
        let intended_outcome = IntendedTerminalOutcome {
            state: operation_state,
            error: error.clone(),
        };
        Transition {
            state: operation_state,
            error,
            inspection_result,
            published_output: published_output.clone(),
        }
        .apply(&mut candidate, &mut deltas, id, now)?;
        clear_pending_app_update(&mut candidate, id, operation_state);
        let failure = candidate
            .operations
            .get(id)
            .and_then(|op| failure_diagnostic(op));
        deltas.extend(prune_live_operations(&mut candidate, now));

        let store = self.clone();
        let operation_id = id.to_owned();
        let candidate_sequence = candidate.sequence;
        let finalizer = tokio::spawn(async move {
            // Keep both the gate and the intended outcome outside the caught
            // future. Even a dropped waiter or a panic after save must leave
            // recovery ordered after the attempted revision.
            let _mutation = mutation;
            let commit = store.commit_terminal(candidate, retention_now, deltas, failure);
            let degraded_error = match AssertUnwindSafe(commit).catch_unwind().await {
                Ok(Ok(deltas)) => {
                    return Ok(AppliedFinalization {
                        deltas,
                        durability: FinalizationDurability::Persisted,
                        state: intended_outcome.state,
                        error: intended_outcome.error,
                        published_output,
                    })
                }
                Ok(Err(error)) => store.terminal_save_error(error),
                Err(_) => store.terminal_worker_panic(),
            };
            store.install_degraded_finalization(
                &operation_id,
                intended_outcome,
                published_output,
                candidate_sequence,
                degraded_error,
            )
        });
        finalizer.await.map_err(|error| {
            self.inner.diagnostics.log(
                "error",
                "terminal_finalizer_task_failed",
                &uuid::Uuid::new_v4().to_string(),
                &error.to_string(),
            );
            AppError::new(
                "state_finalizer_failed",
                "The operation finalizer task stopped unexpectedly before it completed.",
            )
            .retryable(true)
            .with_detail(error.to_string())
        })?
    }

    fn terminal_save_error(&self, error: AppError) -> AppError {
        self.inner.diagnostics.log(
            "error",
            "terminal_state_persistence_failed",
            &error.correlation_id,
            &error.summary,
        );
        AppError::new(
            "state_persistence_failed",
            "The operation finished, but its final state could not be saved.",
        )
        .retryable(true)
        .with_detail(error.summary)
    }

    fn terminal_worker_panic(&self) -> AppError {
        let error = AppError::new(
            "state_finalizer_failed",
            "The operation finished, but its final state worker stopped unexpectedly.",
        )
        .retryable(true)
        .with_detail("The final state will be saved by the next durable command.");
        self.inner.diagnostics.log(
            "error",
            "terminal_finalizer_task_failed",
            &error.correlation_id,
            "The terminal finalizer task panicked.",
        );
        error
    }

    pub(super) async fn commit_terminal(
        &self,
        candidate: StateData,
        retention_now: u64,
        deltas: Vec<StateDelta>,
        failure: Option<(String, String)>,
    ) -> Result<DeltaBatch, AppError> {
        #[cfg(test)]
        self.pause_commit_for_test().await;
        #[cfg(test)]
        if self
            .inner
            .fail_next_finalizer_task
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            panic!("injected finalizer task failure");
        }
        let candidate = self
            .persist_candidate(candidate, retention_now, FINALIZATION_RETRY_DELAYS_MS)
            .await?;
        #[cfg(test)]
        if self
            .inner
            .fail_next_finalizer_after_save
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            panic!("injected finalizer task failure after save");
        }
        self.publish_terminal(candidate, deltas, failure)
    }

    pub(super) fn publish_terminal(
        &self,
        candidate: StateData,
        deltas: Vec<StateDelta>,
        failure: Option<(String, String)>,
    ) -> Result<DeltaBatch, AppError> {
        let latest_sequence = candidate.sequence;
        self.install_candidate(candidate)?;
        let deltas = self.inner.outbox.enqueue(deltas, latest_sequence);
        if let Some((correlation_id, message)) = failure {
            self.inner
                .diagnostics
                .log("error", "operation_failed", &correlation_id, &message);
        }
        self.inner.operation_notify.notify_waiters();
        Ok(deltas)
    }

    fn install_degraded_finalization(
        &self,
        operation_id: &str,
        intended_outcome: IntendedTerminalOutcome,
        published_output: Option<PublishedOutput>,
        candidate_sequence: u64,
        degraded_error: AppError,
    ) -> Result<AppliedFinalization, AppError> {
        let mut fallback = self.lock()?.clone();
        fallback.sequence = fallback.sequence.max(candidate_sequence);
        let operation = fallback
            .operations
            .get_mut(operation_id)
            .ok_or_else(|| AppError::not_found("operation"))?;
        operation.intended_terminal_outcome = Some(Box::new(intended_outcome));
        let mut deltas = Vec::with_capacity(3);
        Transition {
            state: OperationState::Failed,
            error: Some(degraded_error.clone()),
            inspection_result: None,
            published_output: published_output.clone(),
        }
        .apply(&mut fallback, &mut deltas, operation_id, now_ms())?;
        clear_pending_app_update(&mut fallback, operation_id, OperationState::Failed);
        deltas.push(set_persistence_error(
            &mut fallback,
            Some(degraded_error.clone()),
        ));
        Ok(AppliedFinalization {
            deltas: self.publish_terminal(fallback, deltas, None)?,
            durability: FinalizationDurability::Degraded,
            state: OperationState::Failed,
            error: Some(degraded_error),
            published_output,
        })
    }

    pub(super) fn durable_candidate(&self) -> Result<(StateData, Vec<StateDelta>, u64), AppError> {
        let mut candidate = self.lock()?.clone();
        let mut deltas = Vec::new();
        let retention_now = now_ms();
        if candidate.persistence_health.degraded {
            deltas.push(set_persistence_error(&mut candidate, None));
        }
        deltas.extend(prune_live_operations(&mut candidate, retention_now));
        Ok((candidate, deltas, retention_now))
    }

    fn install_candidate(&self, candidate: StateData) -> Result<(), AppError> {
        // Release the reader lock before dropping the previous revision.
        let previous = std::mem::replace(&mut *self.lock()?, candidate);
        drop(previous);
        Ok(())
    }

    async fn persist_candidate(
        &self,
        candidate: StateData,
        retention_now: u64,
        retry_delays_ms: &[u64],
    ) -> Result<StateData, AppError> {
        // The blocking writer borrows the same immutable revision on every
        // attempt. Reclaim it for publication once the writer has returned.
        let candidate = Arc::new(candidate);
        let mut retries = retry_delays_ms.iter();
        loop {
            let writer = self.inner.journal.clone();
            let Err(error) = persist_state(writer, Arc::clone(&candidate), retention_now).await
            else {
                return Ok(Arc::unwrap_or_clone(candidate));
            };
            self.inner.diagnostics.log(
                "error",
                "journal_write_failed",
                &error.correlation_id,
                &error.summary,
            );
            let Some(&delay) = retries.next() else {
                return Err(error);
            };
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        }
    }

    pub(super) async fn commit_candidate(
        &self,
        candidate: StateData,
        mutation: OwnedMutexGuard<()>,
        retention_now: u64,
        publication: Vec<StateDelta>,
    ) -> Result<DeltaBatch, AppError> {
        let store = self.clone();
        tokio::spawn(async move {
            let _mutation = mutation;
            #[cfg(test)]
            store.pause_commit_for_test().await;
            let candidate = store
                .persist_candidate(candidate, retention_now, &[])
                .await?;
            let latest_sequence = candidate.sequence;
            store.install_candidate(candidate)?;
            Ok(store.inner.outbox.enqueue(publication, latest_sequence))
        })
        .await
        .map_err(|_| AppError::internal("The state commit worker stopped unexpectedly."))?
    }
}

fn terminal_progress_from_finalization(
    operation_id: &str,
    applied: &AppliedFinalization,
) -> DownloadProgress {
    let (status, progress) = match applied.state {
        OperationState::Completed => ("completed", 100.0),
        OperationState::Cancelled => ("cancelled", 0.0),
        _ => ("error", 0.0),
    };
    DownloadProgress {
        download_id: operation_id.to_string(),
        status: status.to_string(),
        progress,
        phase: None,
        download_progress: (applied.state == OperationState::Completed).then_some(100.0),
        conversion_progress: None,
        speed: None,
        eta: None,
        error: applied.error.as_ref().map(|error| error.summary.clone()),
        error_code: applied.error.as_ref().map(|error| error.code.clone()),
        error_detail: applied
            .error
            .as_ref()
            .and_then(|error| error.detail.clone()),
        filename: applied
            .published_output
            .as_ref()
            .map(|output| output.path.clone()),
    }
}

fn failure_diagnostic(operation: &OperationSnapshot) -> Option<(String, String)> {
    if operation.state != OperationState::Failed {
        return None;
    }
    let error = operation.error.as_ref()?;
    let mut message = format!("{}: {}", error.code, error.summary);
    if let Some(detail) = error.detail.as_deref() {
        message.push_str("; ");
        message.push_str(detail);
    }
    Some((operation.correlation_id.clone(), message))
}

async fn persist_state(
    store: Arc<JournalStore>,
    state: Arc<StateData>,
    retention_now: u64,
) -> Result<(), AppError> {
    tokio::task::spawn_blocking(move || {
        store.save_owned(state.persistence_journal(), retention_now)
    })
    .await
    .map_err(|_| AppError::internal("The application journal writer stopped unexpectedly."))?
}
