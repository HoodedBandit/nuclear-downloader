use super::reducers::{
    ensure_operation_capacity, next_delta, next_operation_delta, next_queue_item_delta,
    queue_operation, truncate_display_field,
};
use super::transition::{queue_state_for_operation, Transition};
use super::{StateStore, MAX_ACTIVE_OPERATIONS};
use crate::app_error::AppError;
use crate::journal::now_ms;
use crate::models::{
    DownloadProgress, OperationKind, OperationSnapshot, OperationState, RuntimeReadiness,
    StateDelta, StateDeltaValue,
};
use crate::outbox::DeltaBatch;

impl StateStore {
    pub async fn begin_operation(
        &self,
        kind: OperationKind,
        queue_item_id: Option<String>,
    ) -> Result<(OperationSnapshot, DeltaBatch), AppError> {
        self.begin_operation_with_limit(kind, queue_item_id, MAX_ACTIVE_OPERATIONS)
            .await
    }

    pub(super) async fn begin_operation_with_limit(
        &self,
        kind: OperationKind,
        queue_item_id: Option<String>,
        limit: usize,
    ) -> Result<(OperationSnapshot, DeltaBatch), AppError> {
        let mutation = self.inner.mutation_gate.clone().lock_owned().await;
        let now = now_ms();
        let (mut state, mut deltas, retention_now) = self.durable_candidate()?;
        if state.maintenance_active || state.draining {
            return Err(AppError::busy("New work is temporarily paused."));
        }
        ensure_operation_capacity(&state, 1, limit)?;
        let id = uuid::Uuid::new_v4().to_string();
        let operation = queue_operation(&mut state, &mut deltas, id, kind, queue_item_id, now);
        let deltas = self
            .commit_candidate(state, mutation, retention_now, deltas)
            .await?;
        Ok((operation.as_ref().clone(), deltas))
    }

    pub async fn set_operation_state(
        &self,
        id: &str,
        operation_state: OperationState,
        error: Option<AppError>,
    ) -> Result<DeltaBatch, AppError> {
        if operation_state.is_terminal() {
            return self.finalize_operation(id, operation_state, error).await;
        }
        let _mutation = self.inner.mutation_gate.lock().await;
        let mut state = self.lock()?;
        let mut deltas = Vec::with_capacity(2);
        Transition::new(operation_state, error).apply(&mut state, &mut deltas, id, now_ms())?;
        let latest_sequence = state.sequence;
        drop(state);
        let deltas = self.inner.outbox.enqueue(deltas, latest_sequence);
        self.inner.operation_notify.notify_waiters();
        Ok(deltas)
    }

    pub async fn request_cancellation(&self, id: &str) -> Result<StateDelta, AppError> {
        self.mark_cancelling(id, false)
            .await
            .map(|(delta, _)| delta)
    }

    // A single cancellation must own the pending entry before a worker can
    // observe Cancelling. Drains retain their pending IDs for batch recovery.
    pub(crate) async fn mark_cancelling(
        &self,
        id: &str,
        take_pending: bool,
    ) -> Result<(StateDelta, bool), AppError> {
        let _mutation = self.inner.mutation_gate.lock().await;
        let mut guard = self.lock()?;
        let state = &mut *guard;
        let operation = state
            .operations
            .get_mut(id)
            .ok_or_else(|| AppError::not_found("operation"))?;
        if operation.state.is_terminal() {
            return Err(AppError::new(
                "already_terminal",
                "The operation has already finished.",
            ));
        }
        operation.state = OperationState::Cancelling;
        operation.updated_at_ms = now_ms();
        operation.error = None;
        let delta = next_operation_delta(&mut state.sequence, operation);
        // An active drain owns the whole pending list, including any row
        // a concurrent single cancellation also wants to finalize.
        let pending =
            take_pending && !state.draining && super::pending::remove_operation(state, id);
        let latest_sequence = state.sequence;
        drop(guard);
        self.inner
            .outbox
            .enqueue(vec![delta.clone()], latest_sequence);
        Ok((delta, pending))
    }

    /// Returns true only after the accepted report is visible to snapshot
    /// readers and its authoritative deltas have entered the outbox.
    pub async fn apply_download_progress(
        &self,
        progress: &DownloadProgress,
    ) -> Result<bool, AppError> {
        let operation_state = match progress.status.as_str() {
            "queued" => OperationState::Queued,
            "downloading" | "postprocessing" => OperationState::Running,
            "completed" | "cancelled" | "error" => {
                return Err(AppError::new(
                    "terminal_progress_requires_finalization",
                    "Terminal download progress must use the durable finalization path.",
                ));
            }
            _ => return Ok(false),
        };
        if [
            Some(progress.progress),
            progress.download_progress,
            progress.conversion_progress,
        ]
        .into_iter()
        .flatten()
        .any(|percent| !(0.0..=100.0).contains(&percent))
        {
            return Ok(false);
        }
        let _mutation = self.inner.mutation_gate.lock().await;
        let mut guard = self.lock()?;
        let state = &mut *guard;
        let Some(operation) = state.operations.get_mut(&progress.download_id) else {
            return Ok(false);
        };
        if operation.kind != OperationKind::Download
            || operation.state.is_terminal()
            || operation.state == OperationState::Cancelling
            || (operation_state == OperationState::Queued
                && operation.state != OperationState::Queued)
        {
            return Ok(false);
        }
        let item = match operation.queue_item_id.as_deref() {
            Some(id) => match state.queue.get_mut(id) {
                Some(item) if item.latest_operation_id.as_ref() == Some(&progress.download_id) => {
                    Some(item)
                }
                _ => return Ok(false),
            },
            None => None,
        };
        let now = now_ms();
        operation.state = operation_state;
        operation.progress = progress.progress;
        operation.phase.clone_from(&progress.phase);
        if let Some(phase) = &mut operation.phase {
            truncate_display_field(phase);
        }
        operation.error = None;
        operation.updated_at_ms = now;
        let mut deltas = vec![next_operation_delta(&mut state.sequence, operation)];
        // Progress and phase belong to the operation. A running queue row
        // stays immutable across ticks until its actual state changes.
        let row_state = queue_state_for_operation(operation_state);
        if let Some(item) = item.filter(|item| item.state != row_state) {
            item.state = row_state;
            item.updated_at_ms = now;
            deltas.push(next_queue_item_delta(&mut state.sequence, item));
        }
        let latest_sequence = state.sequence;
        drop(guard);
        self.inner.outbox.enqueue(deltas, latest_sequence);
        Ok(true)
    }

    pub async fn dismiss_operation(&self, id: &str) -> Result<DeltaBatch, AppError> {
        let mutation = self.inner.mutation_gate.clone().lock_owned().await;
        let (mut state, mut deltas, retention_now) = self.durable_candidate()?;
        let operation = state
            .operations
            .get(id)
            .ok_or_else(|| AppError::not_found("operation"))?;
        if !operation.state.is_terminal() {
            return Err(AppError::new(
                "operation_active",
                "An active operation cannot be dismissed.",
            ));
        }
        state.operations.shift_remove(id);
        deltas.push(next_delta(
            &mut state,
            StateDeltaValue::OperationRemoved(id.to_string()),
        ));
        for item in state.queue.values_mut() {
            if item.latest_operation_id.as_deref() == Some(id) {
                item.latest_operation_id = None;
                item.updated_at_ms = now_ms();
                deltas.push(next_queue_item_delta(&mut state.sequence, item));
            }
        }
        self.commit_candidate(state, mutation, retention_now, deltas)
            .await
    }

    pub async fn wait_for_terminal(
        &self,
        operation_id: &str,
        timeout: std::time::Duration,
    ) -> Result<OperationSnapshot, AppError> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.inner.operation_notify.notified();
            {
                let state = self.lock()?;
                let operation = state
                    .operations
                    .get(operation_id)
                    .ok_or_else(|| AppError::not_found("operation"))?;
                if operation.state.is_terminal() {
                    return Ok(operation.snapshot());
                }
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() || tokio::time::timeout(remaining, notified).await.is_err() {
                return Err(AppError::new(
                    "cancellation_timeout",
                    "The operation is still cancelling while process cleanup completes.",
                )
                .retryable(true));
            }
        }
    }

    pub async fn set_runtime_readiness(
        &self,
        readiness: RuntimeReadiness,
    ) -> Result<StateDelta, AppError> {
        let _mutation = self.inner.mutation_gate.lock().await;
        let mut state = self.lock()?;
        state.runtime_readiness = readiness;
        let delta = next_delta(
            &mut state,
            StateDeltaValue::RuntimeReadinessChanged(readiness),
        );
        let latest_sequence = state.sequence;
        drop(state);
        self.inner
            .outbox
            .enqueue(vec![delta.clone()], latest_sequence);
        Ok(delta)
    }

    pub(crate) fn operation_status(
        &self,
        id: &str,
    ) -> Result<Option<(OperationKind, OperationState)>, AppError> {
        Ok(self
            .lock()?
            .operations
            .get(id)
            .map(|op| (op.kind, op.state)))
    }

    pub fn operation_state(&self, operation_id: &str) -> Option<OperationState> {
        self.operation_status(operation_id)
            .ok()?
            .map(|(_, state)| state)
    }

    pub fn operation_kind(&self, operation_id: &str) -> Option<OperationKind> {
        self.operation_status(operation_id)
            .ok()?
            .map(|(kind, _)| kind)
    }
}
