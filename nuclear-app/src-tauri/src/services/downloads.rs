use crate::app_error::AppError;
use crate::downloader::process::DownloadJob;
use crate::downloader::{self, ConversionWork, DownloadFailure, DownloadResult, Transfer};
use crate::lifecycle::{DownloadManager, TrackedTaskKind, DOWNLOAD_CAPACITY};
use crate::models::DownloadProgress;
use crate::notifications::{DownloadNotifications, DownloadProgressSink};
use crate::scheduling::run_registered_download;
use crate::state::{self, QueuedDownload, StateStore};
use futures_util::FutureExt;
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub(crate) fn download_notifications(
    store: &StateStore,
    publish_progress: DownloadProgressSink,
) -> DownloadNotifications {
    let progress_store = store.clone();
    let diagnostics = store.diagnostics().clone();
    DownloadNotifications {
        progress: Arc::new(move |progress| {
            let store = progress_store.clone();
            let publish_progress = publish_progress.clone();
            async move {
                if record_download_progress(&store, &progress).await {
                    publish_progress(&progress);
                }
            }
            .boxed()
        }),
        cleanup_warning: Arc::new(move |operation_id, error| {
            diagnostics.log(
                "warning",
                "download_stage_cleanup_failed",
                operation_id,
                error,
            );
        }),
    }
}

pub(crate) async fn record_download_progress(
    store: &StateStore,
    progress: &DownloadProgress,
) -> bool {
    match store.apply_download_progress(progress).await {
        Ok(accepted) => accepted,
        Err(error) => {
            store.diagnostics().log(
                "error",
                "download_progress_state_failed",
                &error.correlation_id,
                &error.summary,
            );
            false
        }
    }
}

pub(crate) async fn finalize_download(
    publish_progress: &DownloadProgressSink,
    store: &StateStore,
    operation_id: &str,
    outcome: DownloadResult<String>,
) {
    let outcome = match outcome {
        Ok(filename) => state::DownloadTerminalOutcome::Completed {
            filename: Some(filename),
        },
        Err(DownloadFailure::Cancelled) => state::DownloadTerminalOutcome::Cancelled,
        Err(DownloadFailure::Failed(error)) => {
            state::DownloadTerminalOutcome::Failed(error.retryable(true))
        }
    };
    match store.finalize_download(operation_id, outcome).await {
        Ok(receipt) => {
            if receipt.durability == state::FinalizationDurability::Degraded {
                store.diagnostics().log(
                    "error",
                    "download_finished_with_degraded_persistence",
                    operation_id,
                    "The worker finished, but its outcome could not be saved. New durable work must first recover persistence.",
                );
            }
            publish_progress(&receipt.progress);
        }
        Err(error) => store.diagnostics().log(
            "error",
            "download_finalization_failed",
            &error.correlation_id,
            &error.summary,
        ),
    }
}

pub(crate) fn spawn_download_workers(
    publish_progress: DownloadProgressSink,
    store: &StateStore,
    manager: &DownloadManager,
) -> Result<(), AppError> {
    let workers = Arc::new(DownloadWorkers {
        manager: manager.clone(),
        store: store.clone(),
        notifications: download_notifications(store, publish_progress.clone()),
        publish_progress,
        stages: Arc::new(Semaphore::new(DOWNLOAD_CAPACITY)),
    });
    for _ in 0..DOWNLOAD_CAPACITY {
        manager.spawn_tracked(TrackedTaskKind::Worker, workers.clone().run())?;
    }
    Ok(())
}

struct DownloadWorkers {
    manager: DownloadManager,
    store: StateStore,
    notifications: DownloadNotifications,
    publish_progress: DownloadProgressSink,
    // Bound staged WebM files independently of the FFmpeg permit. Workers
    // can still serve other formats while all WebM slots are occupied.
    stages: Arc<Semaphore>,
}

impl DownloadWorkers {
    async fn wait_for_transfer(&self) {
        self.store.wait_transfer(true).await;
        if self.stages.available_permits() == 0 {
            tokio::select! {
                _ = self.stages.acquire() => {},
                _ = self.store.wait_transfer(false) => {},
            }
        }
    }

    async fn run(self: Arc<Self>) {
        let shutdown = self.manager.shutdown_token();
        loop {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => return,
                _ = self.wait_for_transfer() => {},
            }
            let claim = match self.manager.wait_worker_claim().await {
                Ok(Some(claim)) => claim,
                Ok(None) => return,
                Err(summary) => {
                    self.store.diagnostics().log(
                        "error",
                        "download_scheduler_failed",
                        &uuid::Uuid::new_v4().to_string(),
                        &summary,
                    );
                    return;
                }
            };
            let slot = self.stages.clone().try_acquire_owned().ok();
            let Some(work) = self.store.take_transfer(slot.is_some()).await else {
                continue;
            };
            let slot = slot.filter(|_| work.queue_item.format == "webm");
            // Dequeue and registration lookup must be atomic with respect
            // to maintenance. Never hold the claim through network or disk I/O.
            let registered = claim.registered_job(&work.operation_id).await;
            drop(claim);
            match registered {
                Ok(job) => self.transfer(work, job, slot).await,
                Err(error) => {
                    let failure = AppError::new("download_registration_missing", error.summary);
                    self.finish(&work.operation_id, Err(DownloadFailure::Failed(failure)))
                        .await;
                }
            }
        }
    }

    async fn transfer(
        self: &Arc<Self>,
        work: QueuedDownload,
        job: DownloadJob,
        slot: Option<OwnedSemaphorePermit>,
    ) {
        let id = work.operation_id;
        let outcome = run_registered_download(&self.store, &self.manager, &id, &job, || {
            downloader::start_download(
                &self.notifications,
                &id,
                work.queue_item.to_download_request(),
                &work.queue_item.title,
                &job,
            )
        })
        .await;
        match outcome {
            Ok(Transfer::Published(path)) => self.finish(&id, Ok(path)).await,
            Ok(Transfer::Convert(stage)) => self.schedule_conversion(id, job, stage, slot).await,
            Err(error) => self.finish(&id, Err(error)).await,
        }
    }

    async fn schedule_conversion(
        self: &Arc<Self>,
        id: String,
        job: DownloadJob,
        stage: Arc<ConversionWork>,
        slot: Option<OwnedSemaphorePermit>,
    ) {
        let Some(slot) = slot else {
            // MP4 intermediates stay bounded by their tracked transfer
            // workers and use the same conversion permit as WebM.
            return self.convert(&id, &job, &stage).await;
        };
        let workers = self.clone();
        let staged = stage.clone();
        let operation_id = id.clone();
        let registered = self
            .manager
            .spawn_tracked(TrackedTaskKind::Conversion, async move {
                let _slot = slot;
                workers.convert(&operation_id, &job, &staged).await;
            });
        if registered.is_err() {
            // Shutdown won registration. This worker still owns the stage and the result.
            stage.cleanup(&self.notifications).await;
            self.finish(&id, Err(DownloadFailure::Cancelled)).await;
        }
    }

    async fn convert(&self, id: &str, job: &DownloadJob, stage: &ConversionWork) {
        let outcome = std::panic::AssertUnwindSafe(stage.convert(
            &self.notifications,
            id,
            job,
            &self.manager,
        ))
        .catch_unwind()
        .await
        .unwrap_or_else(|_| {
            Err(DownloadFailure::Failed(AppError::new(
                "conversion_task_failed",
                "The conversion worker stopped unexpectedly.",
            )))
        });
        stage.cleanup(&self.notifications).await;
        self.finish(id, outcome).await;
    }

    async fn finish(&self, id: &str, outcome: DownloadResult<String>) {
        finalize_download(&self.publish_progress, &self.store, id, outcome).await;
        self.manager.finish(id).await;
    }
}

#[cfg(test)]
mod tests;
