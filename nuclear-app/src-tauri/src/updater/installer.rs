use super::artifact::{
    cleanup_current_artifact, cleanup_file_if_exists, create_prepared_directory,
    open_or_quarantine_cached_installer, open_verified_installer, owner_record_path,
    write_owner_record, CachedInstaller, VerifiedInstaller,
};
use super::emit_install_progress;
use super::release::{sanitize_file_name, SignedInstaller, VerifiedUpdate};
use super::transfer::{self, SignedDownload};
use crate::file_checks::{ensure_no_reparse_components, require_free_space};
use crate::lifecycle::{PublicationKind, UpdateRunError, UpdateTaskContext};
use crate::models::UpdateInstallProgress;
use crate::notifications::UpdateProgressSink;
use reqwest::{Client, Response};
use std::path::Path;
use tokio::fs;

pub(super) async fn download_installer(
    progress: &UpdateProgressSink,
    client: &Client,
    target_dir: &Path,
    verified: &VerifiedUpdate<'_>,
    context: &UpdateTaskContext,
) -> Result<VerifiedInstaller, UpdateRunError> {
    context.check_cancelled()?;
    ensure_no_reparse_components(target_dir)?;
    let installer = &verified.manifest.installer;
    let canonical_path = target_dir.join(sanitize_file_name(&installer.file_name)?);
    let cached = open_or_quarantine_cached_installer(
        target_dir,
        &canonical_path,
        installer.size,
        &installer.sha256,
    )
    .await?;
    context.check_cancelled()?;
    let isolated = match cached {
        CachedInstaller::Verified(lease) => return Ok(lease),
        CachedInstaller::Vacant => false,
        CachedInstaller::UnownedCollision => true,
    };

    require_free_space(target_dir, installer.size, "Installer download")?;
    let response = transfer::request(
        client,
        &verified.installer_asset.browser_download_url,
        "update installer",
        context,
    )
    .await?;
    context.check_cancelled()?;
    let directory = if isolated {
        create_prepared_directory(target_dir, installer.size, &installer.sha256).await?
    } else {
        target_dir.to_owned()
    };
    let result = stage_installer(
        progress,
        response,
        &directory,
        installer,
        &verified.version.to_string(),
        context,
    )
    .await;
    // Only remove the fresh isolated directory if it is still empty. Leave
    // any remaining files and their ownership proof for startup recovery.
    if isolated && result.is_err() && fs::remove_dir(&directory).await.is_ok() {
        if let Ok(record) = owner_record_path(&directory) {
            cleanup_file_if_exists(&record).await;
        }
    }
    result
}

pub(super) async fn stage_installer(
    progress: &UpdateProgressSink,
    response: Response,
    directory: &Path,
    installer: &SignedInstaller,
    version: &str,
    context: &UpdateTaskContext,
) -> Result<VerifiedInstaller, UpdateRunError> {
    context.check_cancelled()?;
    let download = SignedDownload::new(
        response,
        "update installer",
        installer.size,
        &installer.sha256,
    )?;
    let name = sanitize_file_name(&installer.file_name)?;
    let destination = directory.join(&name);
    let partial = directory.join(format!("{name}.{}.part", uuid::Uuid::new_v4()));
    ensure_no_reparse_components(directory)?;
    let file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&partial)
        .await
        .map_err(|error| format!("Failed to create installer temp file: {error}"))?;
    if let Err(error) = write_owner_record(&partial, installer.size, &installer.sha256).await {
        drop(file);
        cleanup_file_if_exists(&partial).await;
        return Err(error.into());
    }

    let report = |status: &str, downloaded_bytes: u64, message: String| {
        emit_install_progress(
            progress,
            UpdateInstallProgress {
                status: status.into(),
                version: version.into(),
                downloaded_bytes,
                total_bytes: Some(installer.size),
                message: Some(message),
            },
        );
    };
    // The transfer consumes the file handle. Every return path below closes
    // it before removing the temporary name and, only on success, its proof.
    let result = async {
        let downloading = |bytes| report("downloading", bytes, format!("Downloading {name}..."));
        downloading(0);
        download.save(file, context, downloading).await?;
        report("verifying", installer.size, format!("Verifying {name}..."));
        publish_installer(&partial, &destination, installer, context).await
    }
    .await;
    cleanup_current_artifact(&partial).await;
    result
}

async fn publish_installer(
    partial: &Path,
    destination: &Path,
    installer: &SignedInstaller,
    context: &UpdateTaskContext,
) -> Result<VerifiedInstaller, UpdateRunError> {
    let publication = context.enter_publication(PublicationKind::InstallerCache)?;
    ensure_no_reparse_components(partial)?;
    // hard_link claims a new name atomically and cannot overwrite a file
    // that appeared during the download.
    fs::hard_link(partial, destination).await.map_err(|error| {
        format!("Failed to publish the verified installer without replacement: {error}")
    })?;
    let lease = open_verified_installer(destination, installer.size, &installer.sha256)
        .await?
        .ok_or("The published installer changed before its execution lease was acquired.")?;
    write_owner_record(destination, installer.size, &installer.sha256).await?;
    drop(publication);
    context.check_cancelled()?;
    Ok(lease)
}
