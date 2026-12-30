use super::data::StateData;
use super::reducers::{
    ensure_operation_capacity, next_operation_delta, queue_operation, upsert_queue_item,
    validate_actionable_field, validate_cookie_config, validate_optional_actionable_field,
};
use super::{StateStore, MAX_ACTIVE_OPERATIONS, MAX_QUEUE_ITEMS};
use crate::app_error::AppError;
use crate::downloader;
use crate::journal::now_ms;
use crate::models::{
    AddQueueItemInput, MediaSelection, OperationKind, OperationSnapshot, OperationState,
    PlaylistAdmissionInput, PlaylistAdmissionKind, PlaylistAdmissionReceipt,
    PlaylistAdmissionResult, PlaylistEntry, PlaylistInfo, QueueItemRecord, QueueItemState,
    QueuePreparation, StateDelta, VideoInfo, APP_SCHEMA_VERSION,
};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

enum ParentPlaylist<'a> {
    Replay(PlaylistAdmissionResult),
    Available(&'a PlaylistInfo),
}

struct AdmissionPlan {
    rows: Vec<QueueItemRecord>,
    pending: usize,
    skipped_count: usize,
}

impl StateStore {
    // Replay must work after an output folder or optional access file has
    // disappeared. For a fresh request finish all file checks before taking
    // either the job admission barrier or the durable mutation gate.
    pub(crate) async fn check_playlist_admission(
        &self,
        input: &AddQueueItemInput,
    ) -> Result<Option<PlaylistAdmissionResult>, AppError> {
        let request = validate_playlist_input(input)?;
        {
            let parent = self
                .lock()?
                .operations
                .get(&input.inspection_operation_id)
                .ok_or_else(|| AppError::not_found("inspection operation"))?
                .share();
            if let Some(receipt) = &parent.playlist_admission {
                return replay_receipt(receipt, request, &request_fingerprint(input)?).map(Some);
            }
            let playlist = available_playlist(&parent)?;
            validate_indices(&request.entry_indices, playlist.entries.len())?;
        }
        downloader::validate_output_settings(
            Some(&input.format),
            Some(&input.quality),
            Some(&input.output_dir),
            input.filename_override.as_deref(),
        )
        .map_err(AppError::invalid)?;
        downloader::validate_access_settings(
            input.cookie_config.as_ref(),
            input.compat_config_path.as_deref(),
        )
        .await
        .map_err(AppError::invalid)?;
        Ok(None)
    }
}

fn replay_receipt(
    receipt: &PlaylistAdmissionReceipt,
    request: &PlaylistAdmissionInput,
    fingerprint: &str,
) -> Result<PlaylistAdmissionResult, AppError> {
    if receipt.request_id != request.request_id || receipt.fingerprint != fingerprint {
        return Err(AppError::new(
            "playlist_request_conflict",
            "The playlist request ID was already used with different input.",
        ));
    }
    Ok(playlist_result(receipt))
}

fn validate_playlist_input(input: &AddQueueItemInput) -> Result<&PlaylistAdmissionInput, AppError> {
    validate_actionable_field("format", &input.format)?;
    validate_actionable_field("quality", &input.quality)?;
    validate_actionable_field("output folder", &input.output_dir)?;
    validate_optional_actionable_field("filename", input.filename_override.as_deref())?;
    validate_optional_actionable_field(
        "compatibility configuration path",
        input.compat_config_path.as_deref(),
    )?;
    validate_cookie_config(input.cookie_config.as_ref())?;
    let playlist = input
        .playlist
        .as_ref()
        .ok_or_else(|| AppError::invalid("Playlist admission requires a playlist request."))?;
    validate_actionable_field("playlist request ID", &playlist.request_id)?;
    if playlist.request_id.is_empty()
        || playlist.request_id.trim() != playlist.request_id
        || playlist.request_id.chars().any(char::is_control)
        || playlist.entry_indices.is_empty()
        || playlist.entry_indices.len() > MAX_QUEUE_ITEMS
    {
        return Err(AppError::invalid("The playlist request is malformed."));
    }
    Ok(playlist)
}

fn request_fingerprint(input: &AddQueueItemInput) -> Result<String, AppError> {
    let encoded = serde_json::to_vec(input)
        .map_err(|_| AppError::internal("Could not fingerprint the playlist request."))?;
    Ok(format!("{:x}", Sha256::digest(encoded)))
}

fn authoritative_playlist<'a>(
    state: &'a StateData,
    input: &AddQueueItemInput,
    request: &PlaylistAdmissionInput,
    fingerprint: &str,
) -> Result<ParentPlaylist<'a>, AppError> {
    let parent = state
        .operations
        .get(&input.inspection_operation_id)
        .ok_or_else(|| AppError::not_found("inspection operation"))?;
    if let Some(receipt) = &parent.playlist_admission {
        return replay_receipt(receipt, request, fingerprint).map(ParentPlaylist::Replay);
    }
    available_playlist(parent).map(ParentPlaylist::Available)
}

fn available_playlist(parent: &OperationSnapshot) -> Result<&PlaylistInfo, AppError> {
    if parent.kind != OperationKind::Inspection || parent.state != OperationState::Completed {
        return Err(AppError::new(
            "inspection_not_completed",
            "The playlist inspection must complete before adding entries.",
        )
        .retryable(true));
    }
    match parent.inspection_result.as_deref() {
        Some(crate::models::UrlInspection::Playlist { playlist }) => Ok(playlist),
        Some(_) => Err(AppError::new(
            "inspection_result_kind",
            "The selected inspection is not a playlist.",
        )),
        None => Err(AppError::new(
            "inspection_result_unavailable",
            "This playlist inspection was already consumed; inspect it again.",
        )
        .retryable(true)),
    }
}

fn plan_rows(
    state: &StateData,
    input: &AddQueueItemInput,
    request: &PlaylistAdmissionInput,
    playlist: &PlaylistInfo,
    output_dir: &str,
    now: u64,
) -> Result<AdmissionPlan, AppError> {
    validate_indices(&request.entry_indices, playlist.entries.len())?;
    let reuse_fingerprint = crate::models::inspection_settings_fingerprint(
        input.cookie_config.as_ref(),
        input.compat_config_path.as_deref(),
    );
    let reuse =
        playlist.inspection_settings_fingerprint.as_deref() == Some(reuse_fingerprint.as_str());
    let mut seen = HashSet::with_capacity(state.queue.len() + request.entry_indices.len());
    seen.extend(
        state
            .queue
            .values()
            .map(|item| row_identity(&item.source_url, item.selection.as_ref())),
    );
    let mut rows = Vec::with_capacity(request.entry_indices.len());
    let mut pending = 0;
    for &index in &request.entry_indices {
        let entry = &playlist.entries[index];
        let selection = entry.selection.as_ref();
        downloader::validate_media_source(
            &entry.url,
            selection,
            (entry.id != entry.url).then_some(entry.id.as_str()),
        )
        .map_err(AppError::invalid)?;
        let ready = if reuse {
            validate_embedded_video(entry, &input.format)?
        } else {
            None
        };
        if seen.insert(row_identity(&entry.url, selection)) {
            pending += usize::from(ready.is_none());
            rows.push(new_queue_item(input, entry, ready, output_dir, now));
        }
    }
    if state.queue.len().saturating_add(rows.len()) > MAX_QUEUE_ITEMS {
        return Err(AppError::new(
            "queue_limit",
            format!("The queue is limited to {MAX_QUEUE_ITEMS} items."),
        ));
    }
    let skipped_count = request.entry_indices.len() - rows.len();
    ensure_operation_capacity(state, pending, MAX_ACTIVE_OPERATIONS)?;
    Ok(AdmissionPlan {
        rows,
        pending,
        skipped_count,
    })
}

fn validate_indices(indices: &[usize], retained: usize) -> Result<(), AppError> {
    // Positions are dense and bounded by the retained playlist. Avoid
    // hashing every index in both the preflight and the locked recheck.
    let mut requested = vec![false; retained];
    for &index in indices {
        if index >= retained || requested[index] {
            return Err(AppError::invalid(
                "Playlist entry indices must be unique and reference retained entries.",
            ));
        }
        requested[index] = true;
    }
    Ok(())
}

fn validate_embedded_video<'a>(
    entry: &'a PlaylistEntry,
    format: &str,
) -> Result<Option<&'a VideoInfo>, AppError> {
    let Some(video) = entry.video.as_deref() else {
        return Ok(None);
    };
    if video.selection != entry.selection || (video.id != entry.id && entry.id != entry.url) {
        return Err(AppError::invalid(
            "A playlist entry's normalized metadata has the wrong identity.",
        ));
    }
    if video.id != entry.id {
        // A URL used as a temporary ID still needs a fresh preparation.
        return Ok(None);
    }
    downloader::validate_audio_output(format, video.has_audio)?;
    Ok(Some(video))
}

// Ordinals locate a child in a particular inspection. Only its identity
// distinguishes it from another child of the same parent URL.
type RowIdentity<'a> = (&'a str, Option<(&'a str, &'a str)>);

fn row_identity<'a>(url: &'a str, selection: Option<&'a MediaSelection>) -> RowIdentity<'a> {
    (
        url,
        selection.map(|s| (s.entry_id.as_str(), s.extractor_key.as_str())),
    )
}

fn apply_plan(
    state: &mut StateData,
    deltas: &mut Vec<StateDelta>,
    parent_id: &str,
    plan: AdmissionPlan,
    request_id: &str,
    fingerprint: String,
    now: u64,
) -> Result<(PlaylistAdmissionResult, Vec<String>), AppError> {
    let count = plan.rows.len();
    let mut item_ids = Vec::with_capacity(count);
    let mut preparation_ids = Vec::with_capacity(plan.pending);
    state.queue.reserve(count);
    state.operations.reserve(plan.pending);
    state.pending_preparations.reserve(plan.pending);
    deltas.reserve(count + plan.pending + 1);
    for item in plan.rows {
        item_ids.push(item.id.clone());
        if let Some(id) = append_row(state, deltas, item, now) {
            preparation_ids.push(id);
        }
    }
    let receipt = PlaylistAdmissionReceipt {
        request_id: request_id.to_owned(),
        fingerprint,
        item_ids,
        skipped_count: plan.skipped_count,
    };
    let result = playlist_result(&receipt);
    let parent = state
        .operations
        .get_mut(parent_id)
        .ok_or_else(|| AppError::not_found("inspection operation"))?;
    parent.inspection_result = None;
    parent.playlist_admission = Some(receipt);
    parent.updated_at_ms = now;
    deltas.push(next_operation_delta(&mut state.sequence, parent));
    Ok((result, preparation_ids))
}

fn append_row(
    state: &mut StateData,
    deltas: &mut Vec<StateDelta>,
    item: QueueItemRecord,
    now: u64,
) -> Option<String> {
    let id = item.id.clone();
    let operation_id = item.latest_operation_id.clone();
    deltas.push(upsert_queue_item(state, item));
    if let Some(operation_id) = &operation_id {
        queue_operation(
            state,
            deltas,
            operation_id.clone(),
            OperationKind::Inspection,
            Some(id),
            now,
        );
        state.pending_preparations.push_back(operation_id.clone());
    }
    operation_id
}

fn new_queue_item(
    input: &AddQueueItemInput,
    entry: &PlaylistEntry,
    ready: Option<&VideoInfo>,
    output_dir: &str,
    now: u64,
) -> QueueItemRecord {
    QueueItemRecord {
        schema_version: APP_SCHEMA_VERSION,
        id: uuid::Uuid::new_v4().to_string(),
        source_url: entry.url.clone(),
        source_media_id: (entry.id != entry.url).then(|| entry.id.clone()),
        title: ready.map_or_else(
            || entry.title.as_ref().unwrap_or(&entry.id).clone(),
            |video| video.title.clone(),
        ),
        available_qualities: ready.map_or_else(Vec::new, |video| video.available_qualities.clone()),
        has_audio: ready.is_some_and(|video| video.has_audio),
        cookie_config: input.cookie_config.clone(),
        format: input.format.clone(),
        quality: input.quality.clone(),
        output_dir: output_dir.to_owned(),
        filename_override: input.filename_override.clone(),
        compat_config_path: input.compat_config_path.clone(),
        selection: entry.selection.clone(),
        preparation: ready.is_none().then_some(QueuePreparation::Pending),
        preparation_operation_id: None,
        state: if ready.is_none() {
            QueueItemState::Queued
        } else {
            QueueItemState::Inert
        },
        latest_operation_id: ready.is_none().then(|| uuid::Uuid::new_v4().to_string()),
        published_output: None,
        created_at_ms: now,
        updated_at_ms: now,
    }
}

impl StateStore {
    #[cfg(test)]
    pub async fn add_playlist_items(
        &self,
        input: AddQueueItemInput,
    ) -> Result<(PlaylistAdmissionResult, Vec<String>), AppError> {
        if let Some(receipt) = self.check_playlist_admission(&input).await? {
            return Ok((receipt, Vec::new()));
        }
        let output_dir = input.output_dir.clone();
        self.add_playlist_items_at_output(input, output_dir, MAX_ACTIVE_OPERATIONS)
            .await
    }

    pub async fn add_playlist_items_at_output(
        &self,
        raw_input: AddQueueItemInput,
        canonical_output: String,
        available_jobs: usize,
    ) -> Result<(PlaylistAdmissionResult, Vec<String>), AppError> {
        let request = validate_playlist_input(&raw_input)?;
        validate_actionable_field("output folder", &canonical_output)?;
        let fingerprint = request_fingerprint(&raw_input)?;
        let mutation = self.inner.mutation_gate.clone().lock_owned().await;
        let now = now_ms();
        let (mut state, mut deltas, retention_now) = self.durable_candidate()?;
        let playlist = match authoritative_playlist(&state, &raw_input, request, &fingerprint)? {
            ParentPlaylist::Replay(result) => return Ok((result, Vec::new())),
            ParentPlaylist::Available(playlist) => playlist,
        };
        downloader::validate_output_settings(
            Some(&raw_input.format),
            Some(&raw_input.quality),
            Some(&canonical_output),
            raw_input.filename_override.as_deref(),
        )
        .map_err(AppError::invalid)?;
        let plan = plan_rows(
            &state,
            &raw_input,
            request,
            playlist,
            &canonical_output,
            now,
        )?;
        if plan.pending > available_jobs {
            return Err(AppError::busy(
                "There are not enough available slots to prepare this playlist.",
            ));
        }
        let (result, preparation_ids) = apply_plan(
            &mut state,
            &mut deltas,
            &raw_input.inspection_operation_id,
            plan,
            &request.request_id,
            fingerprint,
            now,
        )?;
        self.commit_candidate(state, mutation, retention_now, deltas)
            .await?;
        if !preparation_ids.is_empty() {
            self.inner.preparation_notify.notify_waiters();
        }
        Ok((result, preparation_ids))
    }
}

pub(super) fn playlist_result(receipt: &PlaylistAdmissionReceipt) -> PlaylistAdmissionResult {
    PlaylistAdmissionResult {
        kind: PlaylistAdmissionKind::Playlist,
        request_id: receipt.request_id.clone(),
        item_ids: receipt.item_ids.clone(),
        skipped_count: receipt.skipped_count,
    }
}
