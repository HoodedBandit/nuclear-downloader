use super::reducers::{
    authoritative_inspection_video, next_delta, next_operation_delta, next_queue_item_delta,
    prune_live_operations, upsert_queue_item, validate_actionable_field, validate_cookie_config,
    validate_optional_actionable_field,
};
use super::transition::Transition;
use super::{StateData, StateStore, MAX_QUEUE_ITEMS};
use crate::app_error::AppError;
use crate::journal::now_ms;
use crate::models::{
    AddQueueItemInput, OperationKind, OperationState, QueueItemRecord, QueueItemState,
    QueuePreparation, StateDelta, StateDeltaValue, UpdateQueueItemInput, APP_SCHEMA_VERSION,
};
use crate::outbox::DeltaBatch;
use std::collections::{BTreeSet, HashSet};

#[derive(Debug)]
pub(crate) enum QueueRemoval {
    /// No changes made. These metadata workers still own selected rows.
    Waiting(Vec<String>),
    /// Removal committed. Release these cancelled preparation registrations.
    Removed(Vec<String>),
}

fn claimed_preparations(
    state: &StateData,
    removed: &HashSet<&str>,
) -> Result<Vec<String>, AppError> {
    if state.draining {
        return Err(AppError::busy("Cancellation is already in progress."));
    }
    let active = || {
        AppError::new(
            "queue_item_active",
            "A queued or running download cannot be removed.",
        )
    };
    for id in removed {
        let row = state
            .queue
            .get(*id)
            .ok_or_else(|| AppError::not_found("queue item"))?;
        if !row.state.is_editable() && row.preparation.is_none() {
            return Err(active());
        }
    }
    let pending: HashSet<_> = state.pending_preparations.iter().collect();
    let mut claimed = Vec::new();
    for operation in state
        .operations
        .values()
        .filter(|op| !op.state.is_terminal())
    {
        let Some(row_id) = operation
            .queue_item_id
            .as_deref()
            .filter(|id| removed.contains(id))
        else {
            continue;
        };
        let row = state
            .queue
            .get(row_id)
            .ok_or_else(|| AppError::not_found("queue item"))?;
        if operation.kind != OperationKind::Inspection
            || row.preparation.is_none()
            || row.latest_operation_id.as_ref() != Some(&operation.id)
        {
            return Err(active());
        }
        if !pending.contains(&operation.id) {
            claimed.push(operation.id.clone());
        }
    }
    Ok(claimed)
}

fn detach_operations(
    state: &mut StateData,
    removed: &HashSet<&str>,
    deltas: &mut Vec<StateDelta>,
) -> Result<Vec<String>, AppError> {
    let now = now_ms();
    let mut cancelled = Vec::new();
    for (id, operation) in &mut state.operations {
        if !operation
            .queue_item_id
            .as_deref()
            .is_some_and(|id| removed.contains(id))
        {
            continue;
        }
        operation.queue_item_id = None;
        if operation.state.is_terminal() {
            operation.updated_at_ms = now;
            deltas.push(next_operation_delta(&mut state.sequence, operation));
        } else {
            cancelled.push(id.clone());
        }
    }
    // Detached operations use the same terminal reducer without publishing
    // a transient update for a row that is about to disappear.
    deltas.reserve(cancelled.len());
    for id in &cancelled {
        Transition::new(OperationState::Cancelled, None).apply(state, deltas, id, now)?;
    }
    Ok(cancelled)
}

impl StateStore {
    pub async fn add_queue_item(
        &self,
        input: AddQueueItemInput,
    ) -> Result<(QueueItemRecord, DeltaBatch), AppError> {
        validate_actionable_field("format", &input.format)?;
        validate_actionable_field("quality", &input.quality)?;
        validate_actionable_field("output folder", &input.output_dir)?;
        validate_optional_actionable_field("filename", input.filename_override.as_deref())?;
        validate_optional_actionable_field(
            "compatibility configuration path",
            input.compat_config_path.as_deref(),
        )?;
        validate_cookie_config(input.cookie_config.as_ref())?;
        let mutation = self.inner.mutation_gate.clone().lock_owned().await;
        let now = now_ms();
        let (mut state, mut deltas, retention_now) = self.durable_candidate()?;
        let inspection = authoritative_inspection_video(&state, &input.inspection_operation_id)?;
        if let Some(selection) = &inspection.selection {
            selection.validate().map_err(AppError::invalid)?;
        }
        let item = QueueItemRecord {
            schema_version: APP_SCHEMA_VERSION,
            id: uuid::Uuid::new_v4().to_string(),
            source_url: inspection.url.clone(),
            source_media_id: Some(inspection.id.clone()),
            title: inspection.title.clone(),
            available_qualities: inspection.available_qualities.clone(),
            has_audio: inspection.has_audio,
            cookie_config: input.cookie_config,
            format: input.format,
            quality: input.quality,
            output_dir: input.output_dir,
            filename_override: input.filename_override,
            compat_config_path: input.compat_config_path,
            selection: inspection.selection.clone(),
            preparation: None,
            preparation_operation_id: None,
            state: QueueItemState::Inert,
            latest_operation_id: None,
            published_output: None,
            created_at_ms: now,
            updated_at_ms: now,
        };
        deltas.push(upsert_queue_item(&mut state, item.clone()));
        state
            .operations
            .shift_remove(&input.inspection_operation_id);
        deltas.push(next_delta(
            &mut state,
            StateDeltaValue::OperationRemoved(input.inspection_operation_id),
        ));
        let deltas = self
            .commit_candidate(state, mutation, retention_now, deltas)
            .await?;
        Ok((item, deltas))
    }

    // Inspect borrowed metadata before probing a destination. The durable
    // mutation above checks capacity and the authoritative operation again.
    pub(crate) fn validate_video_admission(
        &self,
        input: &AddQueueItemInput,
    ) -> Result<(), AppError> {
        let state = self.lock()?;
        let video = authoritative_inspection_video(&state, &input.inspection_operation_id)?;
        crate::downloader::validate_media_source(
            &video.url,
            video.selection.as_ref(),
            Some(&video.id),
        )
        .map_err(AppError::invalid)?;
        crate::downloader::validate_audio_output(&input.format, video.has_audio)
    }

    pub(crate) fn check_queue_item_update(
        &self,
        id: &str,
        input: &UpdateQueueItemInput,
    ) -> Result<(), AppError> {
        let state = self.lock()?;
        check_settings_change(&state, id, input)
    }

    pub async fn update_queue_item(
        &self,
        id: &str,
        input: UpdateQueueItemInput,
    ) -> Result<DeltaBatch, AppError> {
        validate_optional_actionable_field("format", input.format.as_deref())?;
        validate_optional_actionable_field("quality", input.quality.as_deref())?;
        validate_optional_actionable_field("output folder", input.output_dir.as_deref())?;
        if let Some(filename) = &input.filename_override {
            validate_optional_actionable_field("filename", filename.as_deref())?;
        }
        if let Some(cookie_config) = &input.cookie_config {
            validate_cookie_config(cookie_config.as_ref())?;
        }
        if let Some(compat_config_path) = &input.compat_config_path {
            validate_optional_actionable_field(
                "compatibility configuration path",
                compat_config_path.as_deref(),
            )?;
        }
        let mutation = self.inner.mutation_gate.clone().lock_owned().await;
        let (mut state, mut recovery_deltas, retention_now) = self.durable_candidate()?;
        check_settings_change(&state, id, &input)?;
        let item = state
            .queue
            .get_mut(id)
            .ok_or_else(|| AppError::not_found("queue item"))?;
        if apply_settings(item, input) {
            item.updated_at_ms = now_ms();
            recovery_deltas.push(next_queue_item_delta(&mut state.sequence, item));
        }
        if recovery_deltas.is_empty() {
            return Ok(DeltaBatch::default());
        }
        self.commit_candidate(state, mutation, retention_now, recovery_deltas)
            .await
    }

    /// Commit removal and cancellation of unclaimed playlist work together.
    /// The caller holds the lifecycle claim until the returned registrations
    /// have been released. A live worker must finish before we can detach it.
    pub(crate) async fn remove_queue_items(
        &self,
        ids: &[String],
    ) -> Result<QueueRemoval, AppError> {
        if ids.is_empty() || ids.len() > MAX_QUEUE_ITEMS {
            return Err(AppError::invalid("Select between 1 and 1,000 queue items."));
        }
        let removed = ids.iter().map(String::as_str).collect::<HashSet<_>>();
        if removed.len() != ids.len() {
            return Err(AppError::invalid("Select distinct queue items."));
        }
        let mutation = self.inner.mutation_gate.clone().lock_owned().await;
        let (mut state, mut deltas, retention_now) = self.durable_candidate()?;
        let claimed = claimed_preparations(&state, &removed)?;
        if !claimed.is_empty() {
            return Ok(QueueRemoval::Waiting(claimed));
        }

        state.queue.retain(|id, _| !removed.contains(id.as_str()));
        let cancelled = detach_operations(&mut state, &removed, &mut deltas)?;
        if !cancelled.is_empty() {
            let finished: HashSet<_> = cancelled.iter().collect();
            state
                .pending_preparations
                .retain(|id| !finished.contains(id));
            deltas.extend(prune_live_operations(&mut state, retention_now));
        }
        deltas.push(next_delta(
            &mut state,
            StateDeltaValue::QueueItemsRemoved(ids.to_vec()),
        ));
        self.commit_candidate(state, mutation, retention_now, deltas)
            .await?;
        if !cancelled.is_empty() {
            self.inner.operation_notify.notify_waiters();
        }
        Ok(QueueRemoval::Removed(cancelled))
    }

    pub fn journaled_output_roots(&self) -> Vec<String> {
        let Ok(state) = self.lock() else {
            return Vec::new();
        };
        // A playlist commonly has a thousand entries sharing one directory.
        state
            .queue
            .values()
            .map(|item| item.output_dir.as_str())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(str::to_owned)
            .collect()
    }
}

fn check_settings_change(
    state: &StateData,
    id: &str,
    input: &UpdateQueueItemInput,
) -> Result<(), AppError> {
    let waiting_filename = permits_waiting_filename(state, id, input);
    let item = state
        .queue
        .get(id)
        .ok_or_else(|| AppError::not_found("queue item"))?;
    if !item.state.is_editable() && !waiting_filename {
        return Err(AppError::new(
            "queue_item_active",
            "This download has already been claimed, or the requested settings cannot be changed while queued.",
        ));
    }
    let editing_retry_settings = input.filename_override.is_none()
        && matches!(
            item.state,
            QueueItemState::Failed | QueueItemState::Cancelled | QueueItemState::Interrupted
        );
    if item.preparation == Some(QueuePreparation::Pending) && !editing_retry_settings {
        return Err(AppError::new(
            "queue_item_preparing",
            "A queue item cannot be edited while metadata preparation is pending.",
        ));
    }
    if item.preparation.is_none() {
        if let Some(format) = &input.format {
            crate::downloader::validate_audio_output(format, item.has_audio)?;
        }
    }
    Ok(())
}

fn apply_settings(item: &mut QueueItemRecord, patch: UpdateQueueItemInput) -> bool {
    fn replace<T: PartialEq>(current: &mut T, replacement: Option<T>) -> bool {
        match replacement {
            Some(value) if *current != value => {
                *current = value;
                true
            }
            _ => false,
        }
    }

    // Evaluate every field, including explicit clears, before checking
    // whether the row needs a new timestamp and a durable update.
    [
        replace(&mut item.format, patch.format),
        replace(&mut item.quality, patch.quality),
        replace(&mut item.output_dir, patch.output_dir),
        replace(&mut item.filename_override, patch.filename_override),
        replace(&mut item.cookie_config, patch.cookie_config),
        replace(&mut item.compat_config_path, patch.compat_config_path),
    ]
    .contains(&true)
}

fn permits_waiting_filename(
    state: &super::data::StateData,
    id: &str,
    input: &UpdateQueueItemInput,
) -> bool {
    if input.filename_override.is_none()
        || input.format.is_some()
        || input.quality.is_some()
        || input.output_dir.is_some()
        || input.cookie_config.is_some()
        || input.compat_config_path.is_some()
    {
        return false;
    }
    state.queue.get(id).is_some_and(|item| {
        item.state == QueueItemState::Queued
            && item.preparation.is_none()
            && item
                .latest_operation_id
                .as_ref()
                .is_some_and(|operation_id| {
                    state.pending_downloads.contains(operation_id)
                        && state.operations.get(operation_id).is_some_and(|operation| {
                            operation.kind == crate::models::OperationKind::Download
                                && operation.state == crate::models::OperationState::Queued
                                && operation.queue_item_id.as_deref() == Some(id)
                        })
                })
    })
}
