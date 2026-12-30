use super::data::StateData;
use crate::app_error::AppError;
use crate::models::{
    OperationState, QueueItemRecord, QueueItemState, QueuePreparation, UrlInspection, VideoInfo,
};

pub(super) fn validated_preparation_video<'a>(
    state: &StateData,
    operation_id: &str,
    inspection: Option<&'a UrlInspection>,
) -> Result<Option<&'a VideoInfo>, AppError> {
    let Some(inspection) = inspection else {
        return Ok(None);
    };
    let operation = state
        .operations
        .get(operation_id)
        .ok_or_else(|| AppError::not_found("operation"))?;
    let Some(queue_item_id) = operation.queue_item_id.as_ref() else {
        return Ok(None);
    };
    let item = state
        .queue
        .get(queue_item_id)
        .ok_or_else(|| AppError::not_found("queue item"))?;
    if item.preparation != Some(QueuePreparation::Pending)
        || item.latest_operation_id.as_deref() != Some(operation_id)
        || operation.state == OperationState::Cancelling
    {
        return Err(AppError::new(
            "stale_preparation",
            "This metadata preparation attempt is no longer authoritative.",
        ));
    }
    let video = match inspection {
        UrlInspection::Video { video } => video,
        UrlInspection::Playlist { .. } => {
            return Err(AppError::new(
                "inspection_result_kind",
                "Metadata preparation returned a playlist instead of a video.",
            ));
        }
    };
    if item
        .source_media_id
        .as_deref()
        .is_some_and(|expected| expected != video.id)
        || video.selection != item.selection
    {
        return Err(AppError::new(
            "preparation_identity_mismatch",
            "Prepared metadata did not match the queue item identity.",
        ));
    }
    crate::downloader::validate_audio_output(&item.format, video.has_audio)?;
    Ok(Some(video))
}

pub(super) fn apply_prepared_video(item: &mut QueueItemRecord, video: &VideoInfo) {
    // The validated selection and any existing media ID already match.
    item.title.clone_from(&video.title);
    item.available_qualities
        .clone_from(&video.available_qualities);
    item.has_audio = video.has_audio;
    item.source_media_id.get_or_insert_with(|| video.id.clone());
    item.preparation = None;
    item.latest_operation_id = None;
    item.preparation_operation_id = None;
    item.state = QueueItemState::Inert;
}
