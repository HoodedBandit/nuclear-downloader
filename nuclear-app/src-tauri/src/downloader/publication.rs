mod container;
mod destination;
mod resolution;
mod staging;

use super::errors::{simple_error, DownloadErrorInfo};
use super::naming::build_final_output_path;
use crate::models::DownloadRequest;
use crate::notifications::DownloadNotifications;
#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[cfg(test)]
use super::process::DownloadJob;

pub(super) use destination::publish_staged_output;
use resolution::resolve_staged_output;
#[cfg(test)]
use resolution::{
    final_output_record_path, resolve_recorded_output, MAX_FINAL_OUTPUT_RECORD_BYTES,
    TEST_FINAL_OUTPUT_RECORD_READ_BYTES,
};
#[cfg(test)]
use staging::choose_parent;
use staging::{build_staging_dir, cleanup_staging_dir, reset_staging_dir};
pub(crate) use staging::{cleanup_abandoned_download_stages, private_parent};

/// Retain one checked destination and operation ID across extractor retries,
/// the optional conversion handoff and final cleanup.
#[derive(Debug)]
pub(super) struct DownloadStage {
    pub directory: PathBuf,
    output_dir: PathBuf,
    operation_id: String,
    // Held across child exit, probing, and any queued conversion.
    marker: Mutex<Option<std::fs::File>>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ResolvedOutput {
    pub input: PathBuf,
    pub destination: PathBuf,
    pub native_container: bool,
}

impl DownloadStage {
    pub(super) async fn for_destination(
        destination: &str,
        operation_id: &str,
    ) -> Result<Arc<Self>, DownloadErrorInfo> {
        let destination = PathBuf::from(destination);
        let parent = tokio::task::spawn_blocking(move || {
            staging::choose_parent(&destination, private_parent())
        })
        .await
        .map_err(|_| simple_error("staging_failed", "Could not select the temporary folder."))?;
        Ok(Self::new(parent, operation_id))
    }

    fn new(output_dir: PathBuf, operation_id: &str) -> Arc<Self> {
        Arc::new(Self {
            directory: build_staging_dir(&output_dir, operation_id),
            output_dir,
            operation_id: operation_id.to_owned(),
            marker: Mutex::new(None),
        })
    }

    // Reset and cleanup both recheck ownership by opening the marker. Close
    // the writer first and serialize these two operations on this stage only.
    fn release_marker_for_change(&self) -> std::sync::MutexGuard<'_, Option<std::fs::File>> {
        let mut slot = self
            .marker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        drop(slot.take());
        slot
    }

    pub(super) async fn reset(self: &Arc<Self>) -> Result<(), String> {
        let stage = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut marker = stage.release_marker_for_change();
            *marker = Some(reset_staging_dir(
                &stage.directory,
                &stage.output_dir,
                &stage.operation_id,
            )?);
            Ok(())
        })
        .await
        .map_err(|error| format!("Staging setup task failed: {error}"))?
    }

    pub(super) async fn resolve(
        self: &Arc<Self>,
        request: DownloadRequest,
        title: &str,
    ) -> Result<ResolvedOutput, DownloadErrorInfo> {
        let stage = self.clone();
        let title = title.to_owned();
        tokio::task::spawn_blocking(move || {
            let input = resolve_staged_output(
                &stage.directory,
                request.selection.as_ref(),
                request.expected_media_id.as_deref(),
            )
            .map_err(|error| simple_error(error.code, error.message))?;
            let destination = build_final_output_path(&request, &title, &input)
                .map_err(|error| simple_error("invalid_filename", error))?;
            let native_container = container::native_container(&input, &request.format)?;
            Ok(ResolvedOutput {
                input,
                destination,
                native_container,
            })
        })
        .await
        .map_err(|_| simple_error("staging_failed", "Could not inspect the downloaded file."))?
    }

    pub(super) async fn cleanup(self: &Arc<Self>, notifications: &DownloadNotifications) {
        let stage = self.clone();
        let result = tokio::task::spawn_blocking(move || {
            let _marker = stage.release_marker_for_change();
            cleanup_staging_dir(&stage.directory, &stage.output_dir, &stage.operation_id)
        })
        .await
        .unwrap_or_else(|error| Err(format!("Staging cleanup task failed: {error}")));
        if let Err(error) = result {
            (notifications.cleanup_warning)(&self.operation_id, &error);
        }
    }
}

#[cfg(test)]
use staging::{
    cleanup_abandoned_download_stages_at, verify_staging_marker, STAGING_MARKER_NAME,
    TEST_MARKER_INITIALIZATION_FAILURE, TEST_PARTIAL_MARKER_WRITE_FAILURE,
};

#[cfg(test)]
pub(crate) fn test_create_owned_stage(
    output_root: &Path,
    operation_id: &str,
) -> Result<PathBuf, String> {
    let stage = build_staging_dir(output_root, operation_id);
    reset_staging_dir(&stage, output_root, operation_id)?;
    Ok(stage)
}

#[cfg(test)]
pub(crate) async fn test_publish_staged_file(
    staged_output: &Path,
    desired_path: &Path,
    job: Option<&DownloadJob>,
) -> Result<PathBuf, String> {
    publish_staged_output(staged_output, desired_path, job).await
}

#[cfg(test)]
pub(crate) fn test_cleanup_owned_stage(
    output_root: &Path,
    operation_id: &str,
) -> Result<(), String> {
    cleanup_staging_dir(
        &build_staging_dir(output_root, operation_id),
        output_root,
        operation_id,
    )
}

#[cfg(test)]
pub(crate) fn test_cleanup_abandoned_stages(output_root: &Path) -> Result<(), String> {
    cleanup_abandoned_download_stages_at(output_root, &tokio_util::sync::CancellationToken::new())
}

#[cfg(test)]
mod tests;
