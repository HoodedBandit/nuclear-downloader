use crate::app_error::AppError;
use crate::lifecycle::DownloadManager;
use crate::models::OperationState;
use crate::state::StateStore;

// A whole queue admission owns one cleanup continuation, even for a thousand
// entries. Caller disconnects and unwinds must not create detached per-row tasks.
pub(crate) struct QueueAdmissionGuard<'a> {
    store: &'a StateStore,
    manager: &'a DownloadManager,
    ids: Vec<String>,
}

impl<'a> QueueAdmissionGuard<'a> {
    pub(crate) fn new(
        store: &'a StateStore,
        manager: &'a DownloadManager,
        ids: Vec<String>,
    ) -> Self {
        Self {
            store,
            manager,
            ids,
        }
    }

    pub(crate) fn operation_ids(&self) -> &[String] {
        &self.ids
    }

    pub(crate) fn disarm(mut self) -> Vec<String> {
        std::mem::take(&mut self.ids)
    }

    pub(crate) async fn finalize(mut self, error: AppError) -> AppError {
        // If the caller disappears mid-save, Drop must still finish releasing
        // the pending IDs. Replaying a terminal batch does not save it again.
        cleanup_queue_admission(self.store, self.manager, &self.ids, error.clone()).await;
        self.ids.clear();
        error
    }
}

impl Drop for QueueAdmissionGuard<'_> {
    fn drop(&mut self) {
        if self.ids.is_empty() {
            return;
        }
        let ids = std::mem::take(&mut self.ids);
        let store = self.store.clone();
        let manager = self.manager.clone();
        if let Err(error) = self.manager.spawn_cleanup_continuation(async move {
            cleanup_queue_admission(
                &store,
                &manager,
                &ids,
                AppError::internal("The queue admission stopped unexpectedly."),
            )
            .await;
        }) {
            self.store.diagnostics().log(
                "error",
                "queue_admission_cleanup_registration_failed",
                &error.correlation_id,
                &error.summary,
            );
        }
    }
}

async fn cleanup_queue_admission(
    store: &StateStore,
    manager: &DownloadManager,
    ids: &[String],
    error: AppError,
) {
    if let Err(failure) = store
        .finalize_pending_batch(ids, OperationState::Failed, Some(error))
        .await
    {
        store.diagnostics().log(
            "error",
            "queue_admission_compensation_failed",
            &failure.correlation_id,
            &failure.summary,
        );
        return;
    }
    if let Err(failure) = release_pending_jobs(store, manager, ids).await {
        store.diagnostics().log(
            "error",
            "queue_admission_release_failed",
            &failure.correlation_id,
            &failure.summary,
        );
    }
}

// Call only after terminal publication. Keep pending IDs recoverable until
// deregistration finishes, then filter both deques once under the store gate.
pub(crate) async fn release_pending_jobs(
    store: &StateStore,
    manager: &DownloadManager,
    ids: &[String],
) -> Result<(), AppError> {
    if ids.is_empty() {
        return Ok(());
    }
    manager.finish_jobs(ids.iter().map(String::as_str)).await;
    store.release_pending(ids).await
}

struct InspectionAdmissionCleanup {
    store: StateStore,
    manager: DownloadManager,
    operation_id: String,
}

pub(crate) struct InspectionAdmissionGuard {
    cleanup: Option<InspectionAdmissionCleanup>,
}

impl InspectionAdmissionGuard {
    pub(crate) fn new(store: StateStore, manager: DownloadManager, operation_id: String) -> Self {
        Self {
            cleanup: Some(InspectionAdmissionCleanup {
                store,
                manager,
                operation_id,
            }),
        }
    }

    pub(crate) async fn finalize(mut self, error: AppError) -> AppError {
        if let Some(cleanup) = self.cleanup.take() {
            let diagnostics = cleanup.store.diagnostics().clone();
            if let Some(task) = cleanup.start(error.clone()) {
                if let Err(failure) = task.await {
                    diagnostics.log(
                        "error",
                        "inspection_admission_cleanup_task_failed",
                        &error.correlation_id,
                        &failure.to_string(),
                    );
                }
            }
        }
        error
    }

    pub(crate) fn disarm(mut self) {
        self.cleanup = None;
    }
}

impl Drop for InspectionAdmissionGuard {
    fn drop(&mut self) {
        if let Some(cleanup) = self.cleanup.take() {
            let error = AppError::internal("The inspection admission stopped unexpectedly.");
            drop(cleanup.start(error));
        }
    }
}

impl InspectionAdmissionCleanup {
    fn start(self, error: AppError) -> Option<tauri::async_runtime::JoinHandle<()>> {
        let diagnostics = self.store.diagnostics().clone();
        let manager = self.manager.clone();
        match manager.spawn_cleanup_continuation(cleanup_inspection_admission(self, error)) {
            Ok(task) => Some(task),
            Err(failure) => {
                diagnostics.log(
                    "error",
                    "inspection_admission_cleanup_registration_failed",
                    &failure.correlation_id,
                    &failure.summary,
                );
                None
            }
        }
    }
}

async fn cleanup_inspection_admission(cleanup: InspectionAdmissionCleanup, error: AppError) {
    match cleanup.manager.cancel(&cleanup.operation_id).await {
        Err(cancel_error) if cancel_error.code != "not_found" => {
            cleanup.store.diagnostics().log(
                "warning",
                "inspection_admission_cancel_failed",
                &cancel_error.correlation_id,
                &cancel_error.summary,
            );
        }
        _ => {}
    }
    let result = cleanup
        .store
        .finalize_operation(&cleanup.operation_id, OperationState::Failed, Some(error))
        .await;
    if let Err(finalization_error) = result {
        cleanup.store.diagnostics().log(
            "error",
            "inspection_admission_finalization_failed",
            &finalization_error.correlation_id,
            &finalization_error.summary,
        );
    }
    cleanup.manager.finish(&cleanup.operation_id).await;
}
