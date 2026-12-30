use crate::app_error::AppError;
use crate::downloader;
use crate::lifecycle::{DownloadManager, TrackedTaskKind};
use crate::models::RuntimeReadiness;
use crate::notifications::DownloadProgressSink;
use crate::services::updates::runtime_check_error;
use crate::services::Backend;
use crate::{runtime, updater};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub(crate) fn start(backend: &Backend, current_version: String) -> Result<(), AppError> {
    let store = backend.state_store.clone();
    let startup_report_store = store.clone();
    let manager = backend.download_manager.clone();
    let startup_shutdown = manager.shutdown_token();
    let health = backend.recent_health.clone();
    backend.download_manager.spawn_startup(
        async move {
            let _delta = store.set_maintenance(true, false).await?;
            runtime::recover_runtime_update_transaction()
                .await
                .map_err(|summary| {
                    AppError::new(
                        "runtime_recovery_required",
                        "The interrupted runtime update needs recovery before work can start.",
                    )
                    .with_detail(summary)
                    .retryable(true)
                })?;
            let _deltas = store.reconcile_pending_app_update(&current_version).await?;
            // Verify the tools while the renderer connects and cleanup runs.
            // Both paths share the verified runtime cache below.
            health.start_initial_check(&manager)?;
            cleanup_abandoned_files(&store).await?;
            let mut roots = store.journaled_output_roots();
            schedule_output_cleanup(&manager, store.diagnostics(), move |shutdown| {
                if let Some(private) = downloader::publication::private_parent() {
                    roots.push(private.to_string_lossy().into_owned());
                }
                downloader::publication::cleanup_abandoned_download_stages(&roots, shutdown)
            })?;
            if let Err(summary) = runtime::initialize_runtime_cache(startup_shutdown.clone()).await
            {
                let error = runtime_check_error(
                    "runtime_initialization_failed",
                    summary,
                    &startup_shutdown,
                );
                if startup_shutdown.is_cancelled() {
                    return Err(error);
                }
                store.diagnostics().log(
                    "warning",
                    "runtime_repair_required",
                    &error.correlation_id,
                    &error.summary,
                );
                store
                    .set_runtime_readiness(RuntimeReadiness::RepairRequired)
                    .await?;
            }
            let _delta = store.set_maintenance(false, false).await?;
            Ok(())
        },
        move |result| {
            if let Err(error) = result {
                startup_report_store.diagnostics().log(
                    "error",
                    "startup_admission_closed",
                    &error.correlation_id,
                    &error.summary,
                );
            }
        },
    )
}

// Run once under the profile lock, before admitting inspections or downloads.
async fn cleanup_abandoned_files(store: &crate::state::StateStore) -> Result<(), AppError> {
    let warn = |code: &str, message: &str| {
        store
            .diagnostics()
            .log("warning", code, &uuid::Uuid::new_v4().to_string(), message);
    };
    if let Err(message) = updater::cleanup_owned_installer_stages().await {
        warn("installer_stage_cleanup_failed", &message);
    }
    if let Err(message) = runtime::cleanup_abandoned_runtime_updates().await {
        warn("runtime_cleanup_failed", &message);
    }

    let cookies = tauri::async_runtime::spawn_blocking(downloader::cookies::cleanup_abandoned)
        .await
        .map_err(|_| {
            let error = AppError::new(
                "startup_cleanup_failed",
                "The abandoned-stage cleanup worker stopped unexpectedly.",
            );
            store
                .diagnostics()
                .log("error", &error.code, &error.correlation_id, &error.summary);
            error
        })?;
    if let Err(message) = cookies {
        warn("cookie_cleanup_failed", &message);
    }
    Ok(())
}

// A saved network destination may be offline. Keep scans of user-selected
// folders out of startup admission. Live downloads hold their ownership
// markers open so a concurrent scan skips them.
fn schedule_output_cleanup(
    manager: &DownloadManager,
    diagnostics: &crate::diagnostics::Diagnostics,
    scan: impl FnOnce(&CancellationToken) -> Vec<String> + Send + 'static,
) -> Result<(), AppError> {
    let diagnostics = diagnostics.clone();
    let shutdown = manager.shutdown_token();
    manager.spawn_tracked(TrackedTaskKind::Cleanup, async move {
        let failures = tauri::async_runtime::spawn_blocking(move || scan(&shutdown))
            .await
            .unwrap_or_else(|_| vec!["The output cleanup worker stopped unexpectedly.".to_owned()]);
        for message in failures {
            diagnostics.log(
                "warning",
                "download_stage_cleanup_failed",
                &uuid::Uuid::new_v4().to_string(),
                &message,
            );
        }
    })
}

// This future is driven by the desktop's untracked shutdown task. Registering
// the driver with the coordinator would make it wait on itself.
pub(crate) async fn shutdown(backend: Backend, publish_progress: DownloadProgressSink) {
    let manager = backend.download_manager;
    let store = backend.state_store;
    let cleanup_store = store.clone();
    let cleanup_manager = manager.clone();
    let cleanup_progress = publish_progress.clone();
    let cleanup_shutdown = manager.shutdown_token();
    if let Err(error) = manager.spawn_cleanup_continuation(async move {
        cleanup_shutdown.cancelled().await;
        if let Err(error) = cleanup_store.set_maintenance(true, true).await {
            cleanup_store.diagnostics().log(
                "warning",
                "shutdown_state_failed",
                &error.correlation_id,
                &error.summary,
            );
        }
        let pending_ids = cleanup_store.pending_operation_ids();
        if let Err(error) = crate::services::preparation::finalize_pending_cancellations(
            &cleanup_store,
            &pending_ids,
            &cleanup_progress,
        )
        .await
        {
            cleanup_store.diagnostics().log(
                "error",
                "shutdown_finalization_failed",
                &error.correlation_id,
                &error.summary,
            );
            return;
        }
        if let Err(error) = crate::lifecycle_cleanup::release_pending_jobs(
            &cleanup_store,
            &cleanup_manager,
            &pending_ids,
        )
        .await
        {
            cleanup_store.diagnostics().log(
                "error",
                "shutdown_release_failed",
                &error.correlation_id,
                &error.summary,
            );
        }
    }) {
        store.diagnostics().log(
            "error",
            "shutdown_cleanup_registration_failed",
            &error.correlation_id,
            &error.summary,
        );
    }
    manager.begin_shutdown().await;
    if let Err(timeout) = manager
        .wait_for_shutdown_tasks(Duration::from_secs(15))
        .await
    {
        store.diagnostics().log(
            "warning",
            "shutdown_cleanup_timeout",
            &uuid::Uuid::new_v4().to_string(),
            &format!(
                "Cleanup exceeded the ordinary 15-second grace: {:?}",
                timeout.outstanding
            ),
        );
    }
}

#[cfg(test)]
#[tokio::test]
async fn slow_output_scan_does_not_block_startup_and_is_tracked_through_shutdown() {
    let root = std::env::temp_dir().join(format!("nuclear-scan-{}", uuid::Uuid::new_v4()));
    let diagnostics = crate::diagnostics::Diagnostics::open(root.clone()).unwrap();
    let manager = DownloadManager::new(1, 1, 1);
    let shutdown = manager.shutdown_token();
    manager
        .spawn_tracked(TrackedTaskKind::Worker, async move {
            shutdown.cancelled().await
        })
        .unwrap();
    let (started, ready) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let startup = manager.clone();
    manager
        .spawn_startup(
            async move {
                schedule_output_cleanup(&startup, &diagnostics, move |shutdown| {
                    started.send(shutdown.clone()).unwrap();
                    wait.recv_timeout(Duration::from_secs(5)).unwrap();
                    Vec::new()
                })
            },
            |_| {},
        )
        .unwrap();

    let scan_shutdown = tokio::time::timeout(Duration::from_secs(2), ready)
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), manager.wait_for_startup())
        .await
        .unwrap()
        .unwrap();
    let job = manager.register("while-scanning").await.unwrap();
    assert!(!job.is_cancelled());
    manager.finish("while-scanning").await;
    manager.begin_shutdown().await;
    assert!(scan_shutdown.is_cancelled());
    let pending = manager
        .wait_for_shutdown_tasks(Duration::from_millis(10))
        .await
        .unwrap_err();
    assert!(pending
        .outstanding
        .iter()
        .any(|task| task.kind == TrackedTaskKind::Cleanup));
    release.send(()).unwrap();
    manager
        .wait_for_shutdown_tasks(Duration::from_secs(2))
        .await
        .unwrap();
    std::fs::remove_dir_all(root).unwrap();
}
