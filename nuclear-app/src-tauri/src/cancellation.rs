use crate::app_error::AppError;
use crate::lifecycle::{DownloadManager, DrainCompletion, DrainTicket, TrackedTaskKind};
use crate::models::CancelAllResult;
use crate::notifications::DownloadProgressSink;
use crate::state::StateStore;
use futures_util::FutureExt;
use std::panic::AssertUnwindSafe;
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::watch;

pub(crate) const CANCELLATION_WAIT_TIMEOUT: Duration = Duration::from_secs(10);

struct DrainCleanup {
    manager: DownloadManager,
    store: StateStore,
    publish_progress: DownloadProgressSink,
    ticket: DrainTicket,
}

struct DrainGuard(Option<DrainCleanup>);

impl DrainGuard {
    async fn finish(mut self) -> Result<CancelAllResult, AppError> {
        let result = complete_drain(self.0.as_ref().expect("active drain guard")).await;
        if result.is_ok() {
            self.0.take();
        }
        result
    }
}

impl Drop for DrainGuard {
    fn drop(&mut self) {
        let Some(cleanup) = self.0.take() else {
            return;
        };
        let manager = cleanup.manager.clone();
        let diagnostics = cleanup.store.diagnostics().clone();
        if let Err(error) = manager.spawn_cleanup_continuation(async move {
            let result = AssertUnwindSafe(complete_drain(&cleanup))
                .catch_unwind()
                .await
                .unwrap_or_else(|_| {
                    Err(AppError::internal(
                        "Cancellation recovery stopped unexpectedly.",
                    ))
                });
            if let Err(error) = result {
                cleanup.store.diagnostics().log(
                    "error",
                    "cancel_all_recovery_failed",
                    &error.correlation_id,
                    &error.summary,
                );
            }
        }) {
            diagnostics.log(
                "error",
                "cancel_all_recovery_registration_failed",
                &error.correlation_id,
                &error.summary,
            );
        }
    }
}

async fn complete_drain(cleanup: &DrainCleanup) -> Result<CancelAllResult, AppError> {
    let DrainCleanup {
        manager,
        store,
        publish_progress,
        ticket,
    } = cleanup;
    // A dropped guard from a completed generation must never pause newer work.
    if !manager.owns_drain(*ticket).await {
        return Ok(CancelAllResult {
            idle: false,
            remaining_operation_ids: manager.active_ids().await,
        });
    }
    store.set_maintenance(true, true).await?;
    let pending_ids = store.pending_operation_ids();
    let pending: std::collections::HashSet<_> = pending_ids.iter().collect();
    for operation_id in manager.active_ids().await {
        // Unclaimed work goes straight to the durable cancellation batch.
        if pending.contains(&operation_id) {
            continue;
        }
        match store.request_cancellation(&operation_id).await {
            Ok(_) => {}
            Err(_)
                if store
                    .operation_state(&operation_id)
                    .is_some_and(|state| state.is_terminal()) => {}
            Err(error) => store.diagnostics().log(
                "warning",
                "cancellation_state_failed",
                &error.correlation_id,
                &error.summary,
            ),
        }
    }
    // Admission and worker claims are closed for this drain generation. Keep
    // each pending ID until both finalization and deregistration have completed,
    // so an unwind can repeat cleanup without losing ownership of a pending job.
    crate::services::preparation::finalize_pending_cancellations(
        store,
        &pending_ids,
        publish_progress,
    )
    .await?;
    crate::lifecycle_cleanup::release_pending_jobs(store, manager, &pending_ids).await?;
    match manager.wait_for_drain(*ticket).await {
        DrainCompletion::Idle => {
            store.set_maintenance(false, false).await?;
            let resumed = manager.resume_after_drain(*ticket).await;
            Ok(CancelAllResult {
                idle: resumed,
                // A successful resume atomically observed an empty generation.
                // Work admitted after that point belongs to a new request.
                remaining_operation_ids: if resumed {
                    Vec::new()
                } else {
                    manager.active_ids().await
                },
            })
        }
        DrainCompletion::SupersededByShutdown => Ok(CancelAllResult {
            idle: false,
            remaining_operation_ids: manager.active_ids().await,
        }),
    }
}

type DrainResult = Result<CancelAllResult, AppError>;
type DrainResponse = watch::Receiver<Option<DrainResult>>;

#[derive(Default)]
pub(crate) struct CancellationRequests {
    active: Mutex<Option<DrainResponse>>,
}

impl CancellationRequests {
    pub(crate) async fn cancel_all(
        &self,
        store: StateStore,
        manager: DownloadManager,
        publish_progress: DownloadProgressSink,
    ) -> DrainResult {
        let mut response = self.subscribe(store, &manager, publish_progress)?;
        match tokio::time::timeout(CANCELLATION_WAIT_TIMEOUT, response.changed()).await {
            Ok(_) => response.borrow().clone().unwrap_or_else(|| {
                Err(AppError::internal(
                    "The cancellation result was unavailable.",
                ))
            }),
            Err(_) => Ok(CancelAllResult {
                idle: false,
                remaining_operation_ids: manager.active_ids().await,
            }),
        }
    }

    fn subscribe(
        &self,
        store: StateStore,
        manager: &DownloadManager,
        publish_progress: DownloadProgressSink,
    ) -> Result<DrainResponse, AppError> {
        // Share only the result, never the drain ticket. The retained receiver
        // stays at version zero. A sent value or a closed channel is finished.
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(response) = active.as_ref() {
            if matches!(response.has_changed(), Ok(false)) {
                return Ok(response.clone());
            }
        }
        let (sender, response) = watch::channel(None);
        let task_manager = manager.clone();
        manager.spawn_tracked(TrackedTaskKind::Drain, async move {
            let result = AssertUnwindSafe(async {
                task_manager.wait_for_startup().await?;
                let ticket = task_manager.begin_cancel_all().await?;
                DrainGuard(Some(DrainCleanup {
                    manager: task_manager,
                    store: store.clone(),
                    publish_progress,
                    ticket,
                }))
                .finish()
                .await
            })
            .catch_unwind()
            .await
            .unwrap_or_else(|_| {
                Err(AppError::internal(
                    "The cancellation task stopped unexpectedly; cleanup continues.",
                ))
            });
            if let Err(error) = &result {
                store.diagnostics().log(
                    "error",
                    "cancel_all_drain_failed",
                    &error.correlation_id,
                    &error.summary,
                );
            }
            let _ = sender.send(Some(result));
        })?;
        *active = Some(response.clone());
        Ok(response)
    }
}

#[cfg(test)]
mod tests;
