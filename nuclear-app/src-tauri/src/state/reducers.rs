use super::data::StateData;
use crate::app_error::AppError;
use crate::journal::{now_ms, operation_ids_to_prune};
use crate::models::SharedRecord;
use crate::models::{
    CookieConfig, MediaSelection, OperationKind, OperationSnapshot, OperationState,
    PersistenceHealth, QueueItemRecord, StateDelta, StateDeltaValue, UrlInspection, VideoInfo,
    APP_SCHEMA_VERSION,
};
use std::ops::Deref;
use std::sync::Arc;

pub(super) const MAX_UI_FIELD_BYTES: usize = 4 * 1024;

// Failed terminal writes and their next successful recovery use the same
// health value in the live snapshot and the published sequence.
pub(super) fn set_persistence_error(state: &mut StateData, error: Option<AppError>) -> StateDelta {
    let health = PersistenceHealth {
        degraded: error.is_some(),
        error,
    };
    state.persistence_health = health.clone();
    next_delta(state, StateDeltaValue::PersistenceHealthChanged(health))
}

pub(super) fn clear_pending_app_update(
    state: &mut StateData,
    operation_id: &str,
    operation_state: OperationState,
) {
    if operation_state.is_terminal()
        && state
            .pending_app_update
            .as_ref()
            .is_some_and(|pending| pending.operation_id == operation_id)
    {
        state.pending_app_update = None;
    }
}

pub(super) fn canonical_app_version(raw: &str) -> Result<String, AppError> {
    if raw.trim() != raw {
        return Err(AppError::invalid("Invalid application version."));
    }
    let normalized = raw.strip_prefix('v').unwrap_or(raw);
    let version = semver::Version::parse(normalized)
        .map_err(|_| AppError::invalid("Invalid application version."))?;
    if !version.pre.is_empty() || !version.build.is_empty() {
        return Err(AppError::invalid(
            "Application update versions must be stable semantic versions.",
        ));
    }
    Ok(version.to_string())
}

fn normalize_source_options(
    selection: &mut Option<MediaSelection>,
    thumbnail: &mut Option<String>,
) -> Result<(), AppError> {
    if let Some(selection) = selection {
        selection.validate().map_err(AppError::invalid)?;
        shrink_string(&mut selection.entry_id);
        shrink_string(&mut selection.extractor_key);
    }
    if let Some(thumbnail) = thumbnail {
        validate_actionable_field("thumbnail URL", thumbnail)?;
        shrink_string(thumbnail);
    }
    Ok(())
}

fn normalize_video(video: &mut VideoInfo) -> Result<(), AppError> {
    validate_actionable_field("video ID", &video.id)?;
    if video.id.is_empty() || video.id.trim() != video.id || video.id.chars().any(char::is_control)
    {
        return Err(AppError::invalid(
            "Video ID must be non-empty and canonical.",
        ));
    }
    validate_actionable_field("video URL", &video.url)?;
    shrink_string(&mut video.id);
    shrink_string(&mut video.url);
    normalize_source_options(&mut video.selection, &mut video.thumbnail)?;
    for quality in &mut video.available_qualities {
        validate_actionable_field("quality label", quality)?;
        shrink_string(quality);
    }
    compact_vec(&mut video.available_qualities);
    truncate_display_field(&mut video.title);
    if let Some(channel) = &mut video.channel {
        truncate_display_field(channel);
    }
    Ok(())
}

pub(super) fn normalize_inspection(
    mut inspection: UrlInspection,
) -> Result<UrlInspection, AppError> {
    match &mut inspection {
        UrlInspection::Video { video } => normalize_video(video)?,
        UrlInspection::Playlist { playlist } => {
            if playlist
                .inspection_settings_fingerprint
                .as_ref()
                .is_some_and(|fingerprint| {
                    fingerprint.len() != 64
                        || !fingerprint
                            .bytes()
                            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                })
            {
                return Err(AppError::invalid(
                    "The playlist inspection settings fingerprint is invalid.",
                ));
            }
            truncate_display_field(&mut playlist.title);
            if let Some(channel) = &mut playlist.channel {
                truncate_display_field(channel);
            }
            for entry in &mut playlist.entries {
                validate_actionable_field("playlist entry ID", &entry.id)?;
                if entry.id.is_empty()
                    || entry.id.trim() != entry.id
                    || entry.id.chars().any(char::is_control)
                {
                    return Err(AppError::invalid(
                        "Playlist entry ID must be non-empty and canonical.",
                    ));
                }
                validate_actionable_field("playlist entry URL", &entry.url)?;
                shrink_string(&mut entry.id);
                shrink_string(&mut entry.url);
                normalize_source_options(&mut entry.selection, &mut entry.thumbnail)?;
                if let Some(title) = &mut entry.title {
                    truncate_display_field(title);
                }
                if let Some(video) = &mut entry.video {
                    normalize_video(video)?;
                    if (video.id != entry.id && entry.id != entry.url)
                        || video.selection != entry.selection
                    {
                        return Err(AppError::invalid(
                            "Playlist entry metadata did not match its entry identity.",
                        ));
                    }
                }
            }
            compact_vec(&mut playlist.entries);
        }
    }
    Ok(inspection)
}

pub(super) fn validate_actionable_field(name: &str, value: &str) -> Result<(), AppError> {
    if value.len() > MAX_UI_FIELD_BYTES {
        Err(AppError::new(
            "field_too_large",
            format!("The {name} exceeds the 4 KiB input limit."),
        ))
    } else {
        Ok(())
    }
}

pub(super) fn validate_optional_actionable_field(
    name: &str,
    value: Option<&str>,
) -> Result<(), AppError> {
    value.map_or(Ok(()), |value| validate_actionable_field(name, value))
}

pub(super) fn validate_cookie_config(config: Option<&CookieConfig>) -> Result<(), AppError> {
    let Some(config) = config else {
        return Ok(());
    };
    validate_actionable_field("cookie mode", &config.mode)?;
    validate_actionable_field("cookie browser", &config.browser)?;
    validate_optional_actionable_field("cookie file path", config.cookie_file.as_deref())
}

pub(super) fn truncate_display_field(value: &mut String) {
    if value.len() > MAX_UI_FIELD_BYTES {
        let mut end = MAX_UI_FIELD_BYTES;
        while end > 0 && !value.is_char_boundary(end) {
            end -= 1;
        }
        value.truncate(end);
    }
    shrink_string(value);
}

fn shrink_string(value: &mut String) {
    *value = std::mem::take(value).into_boxed_str().into_string();
}

fn compact_vec<T>(value: &mut Vec<T>) {
    *value = std::mem::take(value).into_boxed_slice().into_vec();
}

pub(super) fn pending_download_index(state: &StateData, allow_webm: bool) -> Option<usize> {
    if state.draining {
        return None;
    }
    state.pending_downloads.iter().position(|operation_id| {
        state.operations.get(operation_id).is_some_and(|operation| {
            operation.state == OperationState::Queued
                && operation
                    .queue_item_id
                    .as_ref()
                    .and_then(|id| state.queue.get(id))
                    .is_some_and(|item| allow_webm || item.format != "webm")
        })
    })
}

pub(super) fn authoritative_inspection_video<'a>(
    state: &'a StateData,
    operation_id: &str,
) -> Result<&'a VideoInfo, AppError> {
    if state.queue.len() >= super::MAX_QUEUE_ITEMS {
        return Err(AppError::new(
            "queue_limit",
            format!("The queue is limited to {} items.", super::MAX_QUEUE_ITEMS),
        ));
    }
    let operation = state
        .operations
        .get(operation_id)
        .ok_or_else(|| AppError::not_found("inspection operation"))?;
    if operation.kind != OperationKind::Inspection {
        return Err(AppError::new(
            "invalid_inspection_operation",
            "The selected operation is not an inspection.",
        ));
    }
    if operation.state != OperationState::Completed {
        return Err(AppError::new(
            "inspection_not_completed",
            "The inspection must complete before adding its result to the queue.",
        )
        .retryable(true));
    }
    match operation.inspection_result.as_deref() {
        Some(UrlInspection::Video { video }) => Ok(video),
        Some(UrlInspection::Playlist { .. }) => Err(AppError::new(
            "inspection_result_kind",
            "Playlist entries must be inspected individually before queueing.",
        )),
        None => Err(AppError::new(
            "inspection_result_unavailable",
            "The inspection result is no longer available; inspect the item again.",
        )
        .retryable(true)),
    }
}

pub(super) fn ensure_operation_capacity(
    state: &StateData,
    additional: usize,
    limit: usize,
) -> Result<(), AppError> {
    let active = state
        .operations
        .values()
        .filter(|operation| !operation.state.is_terminal())
        .count();
    if active.saturating_add(additional) > limit {
        Err(AppError::new(
            "operation_limit",
            format!("At most {limit} operations may be queued or active at once."),
        )
        .retryable(true))
    } else {
        Ok(())
    }
}

pub(super) fn prune_live_operations(state: &mut StateData, now: u64) -> Vec<StateDelta> {
    let pending_app_update_id = state
        .pending_app_update
        .as_ref()
        .map(|pending| pending.operation_id.as_str());
    let removed = operation_ids_to_prune(
        state.operations.values().map(Deref::deref),
        state.queue.values().map(Deref::deref),
        pending_app_update_id,
        now,
    );
    if removed.is_empty() {
        return Vec::new();
    }

    state.operations.retain(|id, _| !removed.contains(id));
    let mut cleared = Vec::new();
    for item in state.queue.values_mut() {
        if item
            .latest_operation_id
            .as_ref()
            .is_some_and(|id| removed.contains(id))
        {
            item.latest_operation_id = None;
            cleared.push(item.share());
        }
    }
    let mut deltas = Vec::with_capacity(removed.len() + cleared.len());
    deltas.extend(
        removed
            .into_iter()
            .map(|id| next_delta(state, StateDeltaValue::OperationRemoved(id))),
    );
    deltas.extend(
        cleared
            .into_iter()
            .map(|item| next_delta(state, StateDeltaValue::QueueItemUpserted(item))),
    );
    deltas
}

pub(super) fn upsert_queue_item(
    state: &mut StateData,
    item: impl Into<SharedRecord<QueueItemRecord>>,
) -> StateDelta {
    let item = item.into();
    let delta = next_queue_item_delta(&mut state.sequence, &item);
    state.queue.insert(item.id.clone(), item);
    delta
}

pub(super) fn next_queue_item_delta(
    sequence: &mut u64,
    item: &SharedRecord<QueueItemRecord>,
) -> StateDelta {
    sequence_delta(sequence, |_| {
        StateDeltaValue::QueueItemUpserted(item.share())
    })
}

pub(super) fn queue_operation(
    state: &mut StateData,
    deltas: &mut Vec<StateDelta>,
    id: String,
    kind: OperationKind,
    queue_item_id: Option<String>,
    now: u64,
) -> Arc<OperationSnapshot> {
    let mut operation = SharedRecord::from(OperationSnapshot {
        schema_version: APP_SCHEMA_VERSION,
        id: id.clone(),
        queue_item_id,
        kind,
        state: OperationState::Queued,
        progress: 0.0,
        phase: None,
        sequence: 0,
        created_at_ms: now,
        updated_at_ms: now,
        finished_at_ms: None,
        error: None,
        inspection_result: None,
        published_output: None,
        intended_terminal_outcome: None,
        playlist_admission: None,
        correlation_id: uuid::Uuid::new_v4().to_string(),
    });
    deltas.push(next_operation_delta(&mut state.sequence, &mut operation));
    let revision = operation.share();
    state.operations.insert(id, operation);
    revision
}

pub(super) fn next_delta(state: &mut StateData, delta: StateDeltaValue) -> StateDelta {
    sequence_delta(&mut state.sequence, |_| delta)
}

pub(super) fn next_operation_delta(
    sequence: &mut u64,
    operation: &mut SharedRecord<OperationSnapshot>,
) -> StateDelta {
    sequence_delta(sequence, |revision| {
        operation.sequence = revision;
        StateDeltaValue::OperationUpserted(operation.share())
    })
}

// Stamp the envelope and the operation it contains in the same step. The
// outbox, command response and subsequent snapshots share that revision.
fn sequence_delta(sequence: &mut u64, value: impl FnOnce(u64) -> StateDeltaValue) -> StateDelta {
    *sequence = sequence.saturating_add(1);
    StateDelta {
        schema_version: APP_SCHEMA_VERSION,
        sequence: *sequence,
        emitted_at_ms: now_ms(),
        delta: value(*sequence),
    }
}
