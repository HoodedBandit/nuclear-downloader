use super::reducers::{prune_live_operations, set_persistence_error};
use super::transition::Transition;
use super::StateStore;
use crate::app_error::AppError;
use crate::journal::now_ms;
use crate::models::{IntendedTerminalOutcome, OperationState, StateDelta};
use crate::outbox::DeltaBatch;
use futures_util::FutureExt;
use std::collections::HashSet;
use std::panic::AssertUnwindSafe;

impl StateStore {
    pub async fn finalize_pending_batch(
        &self,
        ids: &[String],
        operation_state: OperationState,
        error: Option<AppError>,
    ) -> Result<DeltaBatch, AppError> {
        validate_terminal_state(operation_state)?;
        let mutation = self.inner.mutation_gate.clone().lock_owned().await;
        let (mut candidate, mut deltas, retention_now) = self.durable_candidate()?;
        let transition_ids = collect_transition_ids(&candidate, ids)?;
        if transition_ids.is_empty() {
            return Ok(DeltaBatch::default());
        }
        apply_batch_outcome(
            &mut candidate,
            &mut deltas,
            &transition_ids,
            operation_state,
            error.as_ref(),
        )?;
        // A drain can finish entirely in this batch. Apply the same retention
        // as the saved journal now instead of waiting for another operation
        // to finish and trigger a second renderer refresh.
        deltas.extend(prune_live_operations(&mut candidate, retention_now));
        let candidate_sequence = candidate.sequence;
        let store = self.clone();
        let finalizer = tokio::spawn(async move {
            let _mutation = mutation;
            let commit = store.commit_terminal(candidate, retention_now, deltas, None);
            let cause = match AssertUnwindSafe(commit).catch_unwind().await {
                Ok(Ok(deltas)) => return Ok(deltas),
                Ok(Err(error)) => error,
                Err(_) => AppError::new(
                    "state_finalizer_failed",
                    "The pending batch finalizer stopped unexpectedly.",
                ),
            };
            store.install_degraded_pending_batch(
                &transition_ids,
                operation_state,
                error.as_ref(),
                candidate_sequence,
                &cause,
            )
        });
        finalizer.await.map_err(|error| {
            AppError::new(
                "state_finalizer_failed",
                "The pending batch finalizer stopped unexpectedly.",
            )
            .retryable(true)
            .with_detail(error.to_string())
        })?
    }

    fn install_degraded_pending_batch(
        &self,
        ids: &[String],
        intended_state: OperationState,
        intended_error: Option<&AppError>,
        candidate_sequence: u64,
        cause: &AppError,
    ) -> Result<DeltaBatch, AppError> {
        let mut fallback = self.lock()?.clone();
        fallback.sequence = fallback.sequence.max(candidate_sequence);
        let degraded_error = AppError::new(
            "state_persistence_failed",
            "The operations finished, but their final states could not be saved.",
        )
        .retryable(true)
        .with_detail(cause.summary.clone());
        for id in ids {
            let operation = fallback
                .operations
                .get_mut(id)
                .ok_or_else(|| AppError::not_found("operation"))?;
            operation.intended_terminal_outcome = Some(Box::new(IntendedTerminalOutcome {
                state: intended_state,
                error: intended_error.cloned(),
            }));
        }
        let mut deltas = Vec::with_capacity(ids.len() * 2 + 1);
        apply_batch_outcome(
            &mut fallback,
            &mut deltas,
            ids,
            OperationState::Failed,
            Some(&degraded_error),
        )?;
        deltas.push(set_persistence_error(&mut fallback, Some(degraded_error)));
        self.publish_terminal(fallback, deltas, None)
    }
}

fn validate_terminal_state(state: OperationState) -> Result<(), AppError> {
    matches!(state, OperationState::Cancelled | OperationState::Failed)
        .then_some(())
        .ok_or_else(|| {
            AppError::invalid(
                "Pending batch finalization accepts only cancelled or failed outcomes.",
            )
        })
}

fn collect_transition_ids(
    state: &super::data::StateData,
    ids: &[String],
) -> Result<Vec<String>, AppError> {
    // A prior finalizer may already have saved the batch. A terminal
    // operation can then leave history before its registration is released.
    // Only that outstanding registration permits replay of a missing ID.
    let pending = std::cell::LazyCell::new(|| {
        state
            .pending_downloads
            .iter()
            .chain(&state.pending_preparations)
            .collect::<HashSet<_>>()
    });
    let mut unique = HashSet::with_capacity(ids.len());
    let mut transitions = Vec::with_capacity(ids.len());
    for id in ids {
        if !unique.insert(id.as_str()) {
            return Err(AppError::invalid(
                "A pending operation was requested more than once.",
            ));
        }
        let Some(operation) = state.operations.get(id) else {
            if pending.contains(id) {
                continue;
            }
            return Err(AppError::not_found("operation"));
        };
        if operation.state.is_terminal() {
            continue;
        }
        if operation.state == OperationState::Running {
            return Err(AppError::new(
                "operation_active",
                "Only pending, unregistered operations may be finalized as a batch.",
            ));
        }
        transitions.push(id.clone());
    }
    Ok(transitions)
}

fn apply_batch_outcome(
    state: &mut super::data::StateData,
    deltas: &mut Vec<StateDelta>,
    ids: &[String],
    outcome: OperationState,
    error: Option<&AppError>,
) -> Result<(), AppError> {
    let now = now_ms();
    deltas.reserve(ids.len() * 2);
    for id in ids {
        Transition::new(outcome, error.cloned()).apply(state, deltas, id, now)?;
    }
    Ok(())
}
