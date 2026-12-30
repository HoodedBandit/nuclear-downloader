use super::commands::run_tracked_command;
use super::Backend;
use crate::app_error::AppError;
use crate::downloader;
use crate::lifecycle::TrackedTaskKind;
use crate::models::{
    AddQueueItemInput, AddQueueItemResult, BeginOperationResult, OutputDirectoryUpdateResult,
    QueuePriority, UpdateQueueItemInput,
};
use crate::state::StateStore;

#[cfg(test)]
mod tests;

pub(crate) async fn apply_queue_default(
    backend: Backend,
    setting: crate::models::QueueDefault,
) -> Result<(), AppError> {
    let coordinator = backend.download_manager.clone();
    run_tracked_command(&coordinator, TrackedTaskKind::Admission, async move {
        backend.state_store.apply_queue_default(setting).await
    })
    .await
}

pub(crate) async fn update_queue_output_directory(
    backend: Backend,
    output_dir: String,
) -> Result<OutputDirectoryUpdateResult, AppError> {
    let coordinator = backend.download_manager.clone();
    run_tracked_command(&coordinator, TrackedTaskKind::Admission, async move {
        let canonical = downloader::validate_output_directory(&output_dir).await?;
        let updated_item_ids = backend
            .state_store
            .update_queue_output_directory(canonical.clone())
            .await?;
        Ok(OutputDirectoryUpdateResult {
            output_dir: display_output_directory(canonical),
            updated_item_ids,
        })
    })
    .await
}

pub(crate) async fn add_inspection_result_to_queue(
    backend: Backend,
    mut input: AddQueueItemInput,
) -> Result<AddQueueItemResult, AppError> {
    let coordinator = backend.download_manager.clone();
    run_tracked_command(&coordinator, TrackedTaskKind::Admission, async move {
        uuid::Uuid::parse_str(input.inspection_operation_id.trim())
            .map_err(|_| AppError::invalid("Invalid inspection operation ID."))?;
        if input.playlist.is_some() {
            return admit_playlist(&backend, input).await;
        }
        backend.state_store.validate_video_admission(&input)?;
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
        input.output_dir = downloader::validate_output_directory(&input.output_dir).await?;
        let (item, _deltas) = backend.state_store.add_queue_item(input).await?;
        Ok(AddQueueItemResult::Single(Box::new(item)))
    })
    .await
}

async fn admit_playlist(
    backend: &Backend,
    input: AddQueueItemInput,
) -> Result<AddQueueItemResult, AppError> {
    if let Some(receipt) = backend.state_store.check_playlist_admission(&input).await? {
        return Ok(AddQueueItemResult::Playlist(receipt));
    }
    let canonical_output = downloader::validate_output_directory(&input.output_dir).await?;
    let admission = backend.download_manager.reserve_job_capacity().await?;
    let (receipt, ids) = backend
        .state_store
        .add_playlist_items_at_output(input, canonical_output, admission.capacity())
        .await?;
    let cleanup = crate::lifecycle_cleanup::QueueAdmissionGuard::new(
        &backend.state_store,
        &backend.download_manager,
        ids,
    );
    if let Err(error) = admission.publish_subset(cleanup.operation_ids()).await {
        return Err(cleanup.finalize(error).await);
    }
    cleanup.disarm();
    Ok(AddQueueItemResult::Playlist(receipt))
}

pub(crate) async fn update_queue_item(
    backend: Backend,
    item_id: String,
    mut input: UpdateQueueItemInput,
) -> Result<(), AppError> {
    let coordinator = backend.download_manager.clone();
    run_tracked_command(&coordinator, TrackedTaskKind::Admission, async move {
        // Validate replacements independently. A missing old cookie file or
        // disconnected volume must not prevent repairing a different field.
        downloader::validate_output_settings(
            input.format.as_deref(),
            input.quality.as_deref(),
            input.output_dir.as_deref(),
            input.filename_override.as_ref().and_then(Option::as_deref),
        )
        .map_err(AppError::invalid)?;
        downloader::validate_access_settings(
            input.cookie_config.as_ref().and_then(Option::as_ref),
            input.compat_config_path.as_ref().and_then(Option::as_deref),
        )
        .await
        .map_err(AppError::invalid)?;
        if let Some(folder) = &input.output_dir {
            backend
                .state_store
                .check_queue_item_update(&item_id, &input)?;
            input.output_dir = Some(downloader::validate_output_directory(folder).await?);
        }
        let _deltas = backend
            .state_store
            .update_queue_item(&item_id, input)
            .await?;
        Ok(())
    })
    .await
}

pub(crate) async fn remove_queue_items(
    backend: Backend,
    item_ids: Vec<String>,
) -> Result<(), AppError> {
    let coordinator = backend.download_manager.clone();
    run_tracked_command(&coordinator, TrackedTaskKind::Admission, async move {
        // Keep the same barrier as admission. No selected preparation can
        // start between inspection of the batch and its durable removal.
        let manager = &backend.download_manager;
        let store = &backend.state_store;
        let (claim, _) = manager.claim_queue_change().await?;
        loop {
            match store.remove_queue_items(&item_ids).await? {
                crate::state::QueueRemoval::Removed(cancelled) => {
                    manager
                        .finish_jobs(cancelled.iter().map(String::as_str))
                        .await;
                    return Ok(());
                }
                crate::state::QueueRemoval::Waiting(claimed) => {
                    // The metadata worker releases its claim before running.
                    // Never call manager.cancel here: its absent-job fallback
                    // would acquire the same barrier that we already hold.
                    for id in claimed {
                        let job = super::operations::normalize_after_known_operation(
                            store,
                            &id,
                            claim.registered_job(&id).await,
                        )?;
                        if let Some(job) = job {
                            job.cancel();
                            let result = store
                                .wait_for_terminal(
                                    &id,
                                    crate::cancellation::CANCELLATION_WAIT_TIMEOUT,
                                )
                                .await;
                            super::operations::normalize_after_known_operation(store, &id, result)?;
                        }
                    }
                }
            }
        }
    })
    .await
}

pub(crate) async fn enqueue_queue_items(
    backend: Backend,
    item_ids: Vec<String>,
    priority: QueuePriority,
) -> Result<Vec<BeginOperationResult>, AppError> {
    let coordinator = backend.download_manager.clone();
    run_tracked_command(&coordinator, TrackedTaskKind::Admission, async move {
        let admission = backend.download_manager.reserve_job_capacity().await?;
        let (batch, _) = backend
            .state_store
            .enqueue_available(&item_ids, priority, admission.capacity())
            .await?;
        let ids = batch
            .created
            .into_iter()
            .map(|item| item.operation_id)
            .collect();
        let cleanup = crate::lifecycle_cleanup::QueueAdmissionGuard::new(
            &backend.state_store,
            &backend.download_manager,
            ids,
        );
        if let Err(error) = admission.publish_subset(cleanup.operation_ids()).await {
            return Err(cleanup.finalize(error).await);
        }
        // Return one acknowledgement per requested row in caller order.
        let mut created = cleanup
            .disarm()
            .into_iter()
            .map(|operation_id| BeginOperationResult { operation_id });
        let mut result = Vec::with_capacity(item_ids.len());
        for (index, operation_id) in batch.reused {
            result.extend(created.by_ref().take(index - result.len()));
            result.push(BeginOperationResult { operation_id });
        }
        result.extend(created);
        Ok(result)
    })
    .await
}

pub(crate) async fn reveal_download(
    store: &StateStore,
    item_id: &str,
    reveal: impl FnOnce(&std::path::Path) -> Result<(), AppError> + Send + 'static,
) -> Result<(), AppError> {
    let path = store.published_path(item_id)?;
    // A disconnected volume can block metadata lookup. Keep both disk
    // access and the shell launch off the window and async runtime threads.
    tokio::task::spawn_blocking(move || {
        if !path.is_absolute() || !path.is_file() {
            return Err(AppError::new(
                "output_missing",
                "The downloaded file was moved or removed.",
            ));
        }
        reveal(&path)
    })
    .await
    .map_err(|_| AppError::internal("Could not show the downloaded file in Explorer."))?
}

pub(crate) fn default_download_dir() -> Result<String, AppError> {
    dirs::download_dir()
        .or_else(|| dirs::home_dir().map(|dir| dir.join("Downloads")))
        .map(|path| path.to_string_lossy().into_owned())
        .ok_or_else(|| AppError::internal("Could not determine a default downloads folder."))
}

pub(crate) async fn validate_output_directory(path: String) -> Result<String, AppError> {
    downloader::validate_output_directory(&path)
        .await
        .map(display_output_directory)
}

pub(crate) fn display_output_directory(path: String) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = path.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return rest.to_string();
        }
    }
    path
}

pub(crate) async fn edit_outputs(
    backend: Backend,
    item_ids: Vec<String>,
    change: crate::state::OutputEdit,
) -> Result<Vec<String>, AppError> {
    let coordinator = backend.download_manager.clone();
    run_tracked_command(&coordinator, TrackedTaskKind::Admission, async move {
        backend.state_store.edit_outputs(&item_ids, change).await
    })
    .await
}
