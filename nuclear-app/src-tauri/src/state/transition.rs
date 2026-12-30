use super::data::StateData;
use super::preparation::{apply_prepared_video, validated_preparation_video};
use super::reducers::{next_operation_delta, next_queue_item_delta};
use crate::app_error::AppError;
use crate::models::{
    OperationKind, OperationSnapshot, OperationState, PublishedOutput, QueueItemState, StateDelta,
    UrlInspection,
};
use std::sync::Arc;

pub(super) struct Transition {
    pub state: OperationState,
    pub error: Option<AppError>,
    pub inspection_result: Option<Arc<UrlInspection>>,
    pub published_output: Option<PublishedOutput>,
}

impl Transition {
    pub(super) fn new(state: OperationState, error: Option<AppError>) -> Self {
        Self {
            state,
            error,
            inspection_result: None,
            published_output: None,
        }
    }

    fn validate(&self, operation: &OperationSnapshot) -> Result<(), AppError> {
        if operation.state.is_terminal() && operation.state != self.state {
            return Err(AppError::new(
                "invalid_transition",
                "A terminal operation cannot change state.",
            ));
        }
        let published_completion = self.state == OperationState::Completed
            && self.published_output.is_some()
            && operation.kind == OperationKind::Download;
        if operation.state == OperationState::Cancelling
            && !matches!(
                self.state,
                OperationState::Cancelling | OperationState::Cancelled | OperationState::Failed
            )
            && !published_completion
        {
            return Err(AppError::new(
                "invalid_transition",
                "A cancelling operation cannot be started again.",
            ));
        }
        if self.inspection_result.is_some() && operation.kind != OperationKind::Inspection {
            return Err(AppError::new(
                "invalid_inspection_operation",
                "Only an inspection operation may store an inspection result.",
            ));
        }
        Ok(())
    }

    // Validate before changing either record. Append directly to the caller's
    // batch so a bulk cancellation needs no per-attempt delta buffers.
    pub(super) fn apply(
        self,
        state: &mut StateData,
        deltas: &mut Vec<StateDelta>,
        id: &str,
        now: u64,
    ) -> Result<(), AppError> {
        let video = validated_preparation_video(state, id, self.inspection_result.as_deref())?;
        let operation = state
            .operations
            .get_mut(id)
            .ok_or_else(|| AppError::not_found("operation"))?;
        self.validate(operation)?;
        let mut row = operation
            .queue_item_id
            .as_ref()
            .and_then(|item_id| state.queue.get_mut(item_id))
            .filter(|item| item.latest_operation_id.as_deref() == Some(id));
        if let Some(item) = row.as_mut() {
            if let Some(output) = &self.published_output {
                item.published_output = Some(output.clone());
            }
            if let Some(video) = video {
                apply_prepared_video(item, video);
            } else {
                item.state = queue_state_for_operation(self.state);
            }
            item.updated_at_ms = now;
        }

        operation.state = self.state;
        operation.updated_at_ms = now;
        operation.error = self.error;
        if self.inspection_result.is_some() {
            operation.inspection_result = self.inspection_result;
        }
        if self.published_output.is_some() {
            operation.published_output = self.published_output;
        }
        if self.state.is_terminal() {
            operation.finished_at_ms = Some(now);
            operation.phase = None;
            if self.state == OperationState::Completed {
                operation.progress = 100.0;
            }
        }

        deltas.push(next_operation_delta(&mut state.sequence, operation));
        if let Some(item) = row {
            deltas.push(next_queue_item_delta(&mut state.sequence, item));
        }
        Ok(())
    }
}

pub(super) fn queue_state_for_operation(state: OperationState) -> QueueItemState {
    match state {
        OperationState::Queued | OperationState::Starting => QueueItemState::Queued,
        OperationState::Running | OperationState::Cancelling => QueueItemState::Running,
        OperationState::Completed => QueueItemState::Completed,
        OperationState::Failed => QueueItemState::Failed,
        OperationState::Cancelled => QueueItemState::Cancelled,
        OperationState::Interrupted => QueueItemState::Interrupted,
    }
}
