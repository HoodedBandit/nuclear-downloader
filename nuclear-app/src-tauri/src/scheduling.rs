use crate::app_error::AppError;
use crate::downloader::process::DownloadJob;
use crate::downloader::{DownloadFailure, DownloadResult, Transfer};
use crate::lifecycle::DownloadManager;
use crate::models::OperationState;
use crate::state::StateStore;
use futures_util::FutureExt;
use std::future::Future;
use std::panic::AssertUnwindSafe;

pub(crate) async fn run_registered_download<F, Fut>(
    store: &StateStore,
    manager: &DownloadManager,
    operation_id: &str,
    job: &DownloadJob,
    run: F,
) -> DownloadResult<Transfer>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = DownloadResult<Transfer>>,
{
    let _permit = tokio::select! {
        biased;
        _ = job.cancelled() => return Err(DownloadFailure::Cancelled),
        permit = manager.acquire_download_slot() => permit.map_err(|summary| {
            DownloadFailure::Failed(AppError::new("download_scheduler_failed", summary))
        })?,
    };
    if job.is_cancelled() {
        return Err(DownloadFailure::Cancelled);
    }
    if let Err(error) = store
        .set_operation_state(operation_id, OperationState::Running, None)
        .await
    {
        return if job.is_cancelled()
            || store.operation_state(operation_id) == Some(OperationState::Cancelling)
        {
            Err(DownloadFailure::Cancelled)
        } else {
            Err(DownloadFailure::Failed(error))
        };
    }
    if job.is_cancelled() {
        return Err(DownloadFailure::Cancelled);
    }
    // Catch both request construction and polling the transfer future.
    AssertUnwindSafe(async { run().await })
        .catch_unwind()
        .await
        .unwrap_or_else(|_| {
            Err(DownloadFailure::Failed(AppError::new(
                "download_task_failed",
                "The download worker stopped unexpectedly.",
            )))
        })
}
