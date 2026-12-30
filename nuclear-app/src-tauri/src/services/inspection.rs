use super::commands::run_tracked_command;
use super::Backend;
use crate::app_error::AppError;
use crate::downloader;
use crate::downloader::process::DownloadJob;
use crate::lifecycle::{DownloadManager, TrackedTaskKind};
use crate::lifecycle_cleanup::InspectionAdmissionGuard;
use crate::models::{
    self, BeginInspectionInput, BeginOperationResult, OperationKind, OperationState,
};
use crate::state::StateStore;
use futures_util::FutureExt;
use std::panic::AssertUnwindSafe;
use std::time::Duration;

pub(crate) async fn begin_inspection(
    backend: Backend,
    input: BeginInspectionInput,
) -> Result<BeginOperationResult, AppError> {
    let coordinator = backend.download_manager.clone();
    run_tracked_command(&coordinator, TrackedTaskKind::Admission, async move {
        if let Some(selection) = &input.selection {
            selection.validate().map_err(AppError::invalid)?;
        }
        downloader::validate_fetch_request(
            &input.url,
            input.cookie_config.as_ref(),
            input.compat_config_path.as_deref(),
        )
        .await
        .map_err(AppError::invalid)?;
        let admission = backend.download_manager.begin_job_admission(1).await?;
        let (operation, _deltas) = backend
            .state_store
            .begin_operation(OperationKind::Inspection, None)
            .await?;
        let operation_id = operation.id;
        let admission_cleanup = InspectionAdmissionGuard::new(
            backend.state_store.clone(),
            backend.download_manager.clone(),
            operation_id.clone(),
        );
        let job = match admission.publish_started(operation_id.clone()).await {
            Ok(job) => job,
            Err(error) => return Err(admission_cleanup.finalize(error).await),
        };
        let result_id = operation_id.clone();
        let task_store = backend.state_store.clone();
        let manager = backend.download_manager.clone();
        let task = async move {
            let result = run_inspection(&task_store, &manager, &result_id, &input, &job).await;
            let finalized = finalize_inspection_result(&task_store, &result_id, result).await;
            match finalized {
                Ok(_deltas) => {}
                Err(error) => task_store.diagnostics().log(
                    "error",
                    "inspection_finalization_failed",
                    &error.correlation_id,
                    &error.summary,
                ),
            }
            manager.finish(&result_id).await;
        };
        if let Err(error) = backend
            .download_manager
            .spawn_tracked(TrackedTaskKind::Inspection, task)
        {
            return Err(admission_cleanup.finalize(error).await);
        }
        admission_cleanup.disarm();
        Ok(BeginOperationResult { operation_id })
    })
    .await
}

pub(crate) async fn finalize_inspection_result(
    store: &StateStore,
    operation_id: &str,
    result: Result<Option<models::UrlInspection>, AppError>,
) -> Result<crate::outbox::DeltaBatch, AppError> {
    let error = match result {
        Ok(Some(inspection)) => match store.complete_inspection(operation_id, inspection).await {
            Ok(deltas) => return Ok(deltas),
            Err(_) if store.operation_state(operation_id) == Some(OperationState::Cancelling) => {
                return store
                    .finalize_operation(operation_id, OperationState::Cancelled, None)
                    .await;
            }
            Err(error) => error,
        },
        Ok(None) => {
            return store
                .finalize_operation(operation_id, OperationState::Cancelled, None)
                .await
        }
        Err(error) => error,
    };
    // Rejected inspection metadata or resource limits still require a
    // terminal state before the registered worker can be released.
    store
        .finalize_operation(operation_id, OperationState::Failed, Some(error))
        .await
}

// Both interactive inspection and queued playlist preparation have the same
// deadline, panic recovery and child lifetime.
pub(super) async fn run_inspection(
    store: &StateStore,
    manager: &DownloadManager,
    operation_id: &str,
    input: &BeginInspectionInput,
    job: &DownloadJob,
) -> Result<Option<models::UrlInspection>, AppError> {
    let run = bounded_inspection(
        job,
        downloader::inspection::INSPECTION_TIMEOUT,
        async |worker| execute_inspection(store, manager, operation_id, input, worker).await,
    );
    AssertUnwindSafe(run)
        .catch_unwind()
        .await
        .unwrap_or_else(|_| {
            job.terminate_processes();
            Err(AppError::internal(
                "The inspection worker stopped unexpectedly.",
            ))
        })
}

async fn bounded_inspection<T>(
    job: &DownloadJob,
    timeout: Duration,
    run: impl AsyncFnOnce(&DownloadJob) -> Result<T, AppError>,
) -> Result<T, AppError> {
    let worker = job.inspection_worker();
    let future = run(&worker);
    tokio::pin!(future);
    tokio::select! {
        biased;
        _ = tokio::time::sleep(timeout) => {
            // Stop permit acquisition and forbid a new process before draining
            // an already-running child or releasing a held permit.
            worker.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(5), &mut future).await;
            Err(AppError::new(
                "inspection_timeout",
                "The complete inspection exceeded its 120-second deadline.",
            ).retryable(true))
        }
        result = &mut future => result,
    }
}

async fn execute_inspection(
    store: &StateStore,
    manager: &DownloadManager,
    operation_id: &str,
    input: &BeginInspectionInput,
    job: &DownloadJob,
) -> Result<Option<models::UrlInspection>, AppError> {
    if job.is_cancelled() {
        return Ok(None);
    }
    let Some(_permit) = manager
        .acquire_inspection(job)
        .await
        .map_err(AppError::internal)?
    else {
        return Ok(None);
    };
    if job.is_cancelled() {
        return Ok(None);
    }
    match store
        .set_operation_state(operation_id, OperationState::Running, None)
        .await
    {
        Ok(_deltas) => {}
        Err(_)
            if job.is_cancelled()
                || store.operation_state(operation_id) == Some(OperationState::Cancelling) =>
        {
            return Ok(None)
        }
        Err(error) => return Err(error),
    }
    match downloader::inspection::inspect_url(
        &input.url,
        input.cookie_config.as_ref(),
        input.compat_config_path.as_deref(),
        input.selection.as_ref(),
        job,
    )
    .await
    {
        Ok(mut inspection) => {
            if let models::UrlInspection::Playlist { playlist } = &mut inspection {
                playlist.inspection_settings_fingerprint =
                    Some(models::inspection_settings_fingerprint(
                        input.cookie_config.as_ref(),
                        input.compat_config_path.as_deref(),
                    ));
            }
            Ok(Some(inspection))
        }
        Err(_) if job.is_cancelled() => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
#[tokio::test]
async fn expired_inspection_never_starts_during_cleanup() {
    let manager = crate::lifecycle::create_download_manager();
    let job = DownloadJob::default();
    let permit = manager.acquire_inspection(&job).await.unwrap().unwrap();
    let mut started = false;
    let mut stopped = false;
    let (result, ()) = tokio::join!(
        bounded_inspection(&job, Duration::from_millis(10), async |worker| {
            started = manager.acquire_inspection(worker).await.unwrap().is_some();
            stopped = worker.is_cancelled();
            Ok(())
        }),
        async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            drop(permit);
        }
    );
    assert_eq!(result.unwrap_err().code, "inspection_timeout");
    assert!(!job.is_cancelled());
    assert!(
        !started,
        "expired worker acquired the released inspection slot"
    );
    assert!(stopped);
    let worker = job.inspection_worker();
    job.cancel();
    assert!(worker.is_cancelled());
}
