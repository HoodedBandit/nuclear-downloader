mod ownership;
mod path;

#[cfg(test)]
use super::release::parse_semver;
use crate::file_checks::{
    ensure_no_reparse_components, is_reparse_metadata, is_reparse_or_symlink, open_for_verification,
};
#[cfg(test)]
pub(super) use ownership::read_owner_record_bytes;
pub(super) use ownership::{
    is_exact_owned_installer_name, is_owned_partial_installer_name, owner_record_path,
    write_owner_record,
};
use ownership::{read_owner_record, OWNER_RECORD_SUFFIX};
#[cfg(test)]
pub(super) use path::UPDATE_LOCK_FILE_NAME;
pub(super) use path::{
    cleanup_current_artifact, cleanup_file_if_exists, updater_directory, UpdateDirectoryLock,
};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use tokio::fs;
#[cfg(test)]
use tokio::io::AsyncWriteExt;

#[cfg(test)]
use crate::lifecycle::UpdateRunError;

pub(super) use super::transfer::DOWNLOAD_LIMIT as INSTALLER_LIMIT;

/// A cryptographically verified installer whose open file handle prevents
/// write/delete sharing until Windows has successfully created the process.
/// The path alone is never treated as the authorization to execute.
pub(super) struct VerifiedInstaller {
    path: PathBuf,
    _read_lease: std::fs::File,
}

impl VerifiedInstaller {
    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}

pub(super) enum CachedInstaller {
    Vacant,
    Verified(VerifiedInstaller),
    UnownedCollision,
}

/// A fully verified installer whose file and updater-directory leases remain
/// held until the caller has persisted the handoff and created the process.
pub(crate) struct InstallerHandoff {
    pub(super) expected_version: String,
    pub(super) installer_name: String,
    pub(super) installer_size: u64,
    pub(super) installer: VerifiedInstaller,
    pub(super) _directory_lock: UpdateDirectoryLock,
}

impl InstallerHandoff {
    pub(crate) fn expected_version(&self) -> &str {
        &self.expected_version
    }

    pub(crate) fn installer_name(&self) -> &str {
        &self.installer_name
    }

    pub(crate) fn installer_size(&self) -> u64 {
        self.installer_size
    }

    pub(crate) fn installer_path(&self) -> &Path {
        self.installer.path()
    }
}

pub(crate) async fn cleanup_owned_installer_stages() -> Result<(), String> {
    let target_dir = updater_directory();
    let _directory_lock = UpdateDirectoryLock::acquire(&target_dir)?;
    cleanup_owned_prepared_directories(&target_dir).await?;
    cleanup_owned_partial_installers(&target_dir).await
}

#[cfg(test)]
pub(crate) async fn test_installer_handoff(
    root: &Path,
    expected_version: &str,
) -> Result<InstallerHandoff, UpdateRunError> {
    let version = parse_semver(expected_version)?;
    if version.to_string() != expected_version {
        return Err("The test installer version must be canonical SemVer.".into());
    }

    let directory_lock = UpdateDirectoryLock::acquire(root)?;
    let installer_name = format!("Nuclear.Downloader_{expected_version}_x64-setup.exe");
    let installer_path = root.join(&installer_name);
    const INSTALLER_BYTES: &[u8] = b"nuclear-test-installer";
    let installer_sha256 = format!("{:x}", Sha256::digest(INSTALLER_BYTES));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&installer_path)
        .await
        .map_err(|error| format!("Failed to create test installer: {error}"))?;
    let write_result = async {
        file.write_all(INSTALLER_BYTES).await?;
        file.sync_all().await
    }
    .await;
    if let Err(error) = write_result {
        drop(file);
        cleanup_file_if_exists(&installer_path).await;
        return Err(format!("Failed to persist test installer: {error}").into());
    }
    drop(file);

    if let Err(error) = write_owner_record(
        &installer_path,
        INSTALLER_BYTES.len() as u64,
        &installer_sha256,
    )
    .await
    {
        cleanup_current_artifact(&installer_path).await;
        return Err(error.into());
    }
    let installer = match open_verified_installer(
        &installer_path,
        INSTALLER_BYTES.len() as u64,
        &installer_sha256,
    )
    .await
    {
        Ok(Some(installer)) => installer,
        Ok(None) => {
            cleanup_current_artifact(&installer_path).await;
            return Err("The test installer could not acquire its verified lease.".into());
        }
        Err(error) => {
            cleanup_current_artifact(&installer_path).await;
            return Err(error.into());
        }
    };

    Ok(InstallerHandoff {
        expected_version: expected_version.to_string(),
        installer_name,
        installer_size: INSTALLER_BYTES.len() as u64,
        installer,
        _directory_lock: directory_lock,
    })
}

pub(super) async fn cleanup_owned_partial_installers(target_dir: &Path) -> Result<(), String> {
    ensure_no_reparse_components(target_dir)?;
    let mut entries = fs::read_dir(target_dir)
        .await
        .map_err(|error| format!("Failed to inspect the updater directory: {error}"))?;
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|error| format!("Failed to enumerate the updater directory: {error}"))?
    {
        let name = entry.file_name().to_string_lossy().to_string();
        if !is_owned_partial_installer_name(&name) {
            continue;
        }
        let path = entry.path();
        let Ok(Some((record_path, _record))) = read_owner_record(&path).await else {
            continue;
        };
        let metadata = fs::symlink_metadata(&path)
            .await
            .map_err(|error| format!("Failed to inspect abandoned updater data: {error}"))?;
        if !metadata.is_file() || is_reparse_metadata(&metadata) {
            continue;
        }
        ensure_no_reparse_components(&path)?;
        if is_reparse_or_symlink(&path)? {
            continue;
        }
        fs::remove_file(path).await.map_err(|error| {
            format!("Failed to remove an abandoned updater partial file: {error}")
        })?;
        cleanup_file_if_exists(&record_path).await;
    }
    Ok(())
}

pub(super) async fn cleanup_owned_prepared_directories(target_dir: &Path) -> Result<(), String> {
    ensure_no_reparse_components(target_dir)?;
    let mut entries = fs::read_dir(target_dir)
        .await
        .map_err(|error| format!("Failed to inspect the updater directory: {error}"))?;
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|error| format!("Failed to enumerate the updater directory: {error}"))?
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_prefix("prepared-") else {
            continue;
        };
        if uuid::Uuid::parse_str(id).is_err() {
            continue;
        }
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)
            .await
            .map_err(|error| format!("Failed to inspect prepared updater data: {error}"))?;
        if !metadata.is_dir() || is_reparse_metadata(&metadata) {
            continue;
        }
        let Ok(Some((directory_record_path, directory_record))) = read_owner_record(&path).await
        else {
            continue;
        };

        let Some(child_paths) = verified_prepared_files(&path, &directory_record).await? else {
            continue;
        };
        for child_path in child_paths {
            fs::remove_file(&child_path)
                .await
                .map_err(|error| format!("Failed to remove prepared updater residue: {error}"))?;
        }
        fs::remove_dir(&path)
            .await
            .map_err(|error| format!("Failed to remove a prepared updater directory: {error}"))?;
        cleanup_file_if_exists(&directory_record_path).await;
    }
    Ok(())
}

// A prepared directory belongs to one transfer. It can contain the
// partial, the published installer and their two adjacent owner records.
// Validate the complete set before removing any member.
async fn verified_prepared_files(
    directory: &Path,
    owner: &ownership::OwnedArtifactRecord,
) -> Result<Option<Vec<PathBuf>>, String> {
    let mut entries = fs::read_dir(directory)
        .await
        .map_err(|error| format!("Failed to inspect prepared updater contents: {error}"))?;
    let mut installer = None;
    let mut partial = None;
    let mut markers = Vec::with_capacity(2);
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|error| format!("Failed to enumerate prepared updater contents: {error}"))?
    {
        let filename = entry.file_name();
        let Some(name) = filename.to_str() else {
            return Ok(None);
        };
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)
            .await
            .map_err(|error| format!("Failed to inspect a prepared updater artifact: {error}"))?;
        if !metadata.is_file() || is_reparse_metadata(&metadata) {
            return Ok(None);
        }
        if markers.len() < 2 && name.ends_with(OWNER_RECORD_SUFFIX) {
            markers.push(path);
        } else if installer.is_none() && is_exact_owned_installer_name(name) {
            installer = Some(path);
        } else if partial.is_none()
            && metadata.len() <= owner.installer_size
            && is_owned_partial_installer_name(name)
        {
            partial = Some(path);
        } else {
            return Ok(None);
        }
    }

    let count = usize::from(partial.is_some()) + usize::from(installer.is_some());
    if markers.len() != count {
        return Ok(None);
    }
    for path in partial.iter().chain(&installer) {
        let Ok(Some((record_path, record))) = read_owner_record(path).await else {
            return Ok(None);
        };
        if !markers.contains(&record_path)
            || record.installer_size != owner.installer_size
            || record.installer_sha256 != owner.installer_sha256
        {
            return Ok(None);
        }
    }
    // A valid marker alone cannot establish that a completed installer
    // has not since been replaced. Partial data has no final digest yet.
    if let Some(path) = &installer {
        let Ok(Some(_verified)) =
            open_verified_installer(path, owner.installer_size, &owner.installer_sha256).await
        else {
            return Ok(None);
        };
    }
    Ok(Some(
        partial
            .into_iter()
            .chain(installer)
            .chain(markers)
            .collect(),
    ))
}

pub(super) async fn cleanup_owned_old_installers(
    target_dir: &Path,
    current_installer_name: &str,
) -> Result<(), String> {
    ensure_no_reparse_components(target_dir)?;
    let mut entries = fs::read_dir(target_dir)
        .await
        .map_err(|error| format!("Failed to inspect the updater directory: {error}"))?;
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|error| format!("Failed to enumerate the updater directory: {error}"))?
    {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == current_installer_name || !is_exact_owned_installer_name(&name) {
            continue;
        }
        let path = entry.path();
        let Ok(Some((record_path, record))) = read_owner_record(&path).await else {
            continue;
        };
        let Ok(Some(lease)) =
            open_verified_installer(&path, record.installer_size, &record.installer_sha256).await
        else {
            continue;
        };
        drop(lease);
        fs::remove_file(&path)
            .await
            .map_err(|error| format!("Failed to remove an old updater installer: {error}"))?;
        cleanup_file_if_exists(&record_path).await;
    }
    Ok(())
}

pub(super) async fn open_or_quarantine_cached_installer(
    target_dir: &Path,
    final_path: &Path,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<CachedInstaller, String> {
    ensure_no_reparse_components(target_dir)?;
    match fs::symlink_metadata(final_path).await {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let record_path = owner_record_path(final_path)?;
            return match fs::symlink_metadata(record_path).await {
                Ok(_) => Ok(CachedInstaller::UnownedCollision),
                Err(record_error) if record_error.kind() == std::io::ErrorKind::NotFound => {
                    Ok(CachedInstaller::Vacant)
                }
                Err(record_error) => Err(format!(
                    "Failed to inspect cached installer ownership data: {record_error}"
                )),
            };
        }
        Err(error) => return Err(format!("Failed to inspect the cached installer: {error}")),
    }

    match open_verified_installer(final_path, expected_size, expected_sha256).await {
        Ok(Some(installer)) => return Ok(CachedInstaller::Verified(installer)),
        Ok(None) => {}
        Err(_) => {}
    }

    let owner = match read_owner_record(final_path).await {
        Ok(owner) => owner,
        Err(_) => return Ok(CachedInstaller::UnownedCollision),
    };
    let Some((record_path, record)) = owner else {
        return Ok(CachedInstaller::UnownedCollision);
    };
    if record.installer_size != expected_size || record.installer_sha256 != expected_sha256 {
        return Ok(CachedInstaller::UnownedCollision);
    }

    quarantine_cached_installer(target_dir, final_path, &record_path).await?;
    Ok(CachedInstaller::Vacant)
}

pub(super) async fn quarantine_cached_installer(
    target_dir: &Path,
    final_path: &Path,
    record_path: &Path,
) -> Result<PathBuf, String> {
    ensure_no_reparse_components(target_dir)?;
    if final_path.parent() != Some(target_dir) {
        return Err("The cached installer is outside the updater directory.".into());
    }
    let file_name = final_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "The cached installer name is invalid.".to_string())?;
    if !is_exact_owned_installer_name(file_name) {
        return Err("The cached installer is not an owned canonical installer.".into());
    }
    fs::symlink_metadata(final_path)
        .await
        .map_err(|error| format!("Failed to inspect the invalid cached installer: {error}"))?;

    let quarantine_path = target_dir.join(format!(
        "{file_name}.invalid.{}.quarantine",
        uuid::Uuid::new_v4()
    ));
    let quarantine_record_path = owner_record_path(&quarantine_path)?;
    match fs::symlink_metadata(&quarantine_path).await {
        Ok(_) => return Err("The updater quarantine destination already exists.".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "Failed to inspect the quarantine destination: {error}"
            ));
        }
    }
    fs::rename(final_path, &quarantine_path)
        .await
        .map_err(|error| format!("Failed to quarantine the invalid cached installer: {error}"))?;
    if let Err(record_error) = fs::rename(record_path, &quarantine_record_path).await {
        return match fs::rename(&quarantine_path, final_path).await {
            Ok(()) => Err(format!(
                "Failed to quarantine installer ownership data: {record_error}"
            )),
            Err(rollback_error) => Err(format!(
                "Failed to quarantine installer ownership data ({record_error}) and failed to restore the installer ({rollback_error})."
            )),
        };
    }
    Ok(quarantine_path)
}

pub(super) async fn create_prepared_directory(
    target_dir: &Path,
    installer_size: u64,
    installer_sha256: &str,
) -> Result<PathBuf, String> {
    ensure_no_reparse_components(target_dir)?;
    for _ in 0..4 {
        let path = target_dir.join(format!("prepared-{}", uuid::Uuid::new_v4()));
        match fs::create_dir(&path).await {
            Ok(()) => {
                ensure_no_reparse_components(&path)?;
                if let Err(error) =
                    write_owner_record(&path, installer_size, installer_sha256).await
                {
                    let _ = fs::remove_dir(&path).await;
                    return Err(error);
                }
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "Failed to create an isolated installer directory: {error}"
                ));
            }
        }
    }
    Err("Failed to allocate a unique isolated installer directory.".into())
}

pub(super) async fn open_verified_installer(
    path: &Path,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<Option<VerifiedInstaller>, String> {
    let path = path.to_path_buf();
    let expected_sha256 = expected_sha256.to_string();
    tokio::task::spawn_blocking(move || {
        open_verified_installer_sync(&path, expected_size, &expected_sha256)
    })
    .await
    .map_err(|error| format!("Installer verification worker failed: {error}"))?
}

pub(super) fn open_verified_installer_sync(
    path: &Path,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<Option<VerifiedInstaller>, String> {
    ensure_no_reparse_components(path)?;
    let path_metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("Failed to inspect an existing updater artifact: {error}"))?;
    if !path_metadata.is_file()
        || is_reparse_metadata(&path_metadata)
        || path_metadata.len() != expected_size
        || path_metadata.len() > INSTALLER_LIMIT
    {
        return Ok(None);
    }

    let mut file = open_for_verification(path)
        .map_err(|error| format!("Failed to open an existing updater artifact: {error}"))?;

    ensure_no_reparse_components(path)?;
    let opened_metadata = file
        .metadata()
        .map_err(|error| format!("Failed to inspect the opened updater artifact: {error}"))?;
    if !opened_metadata.is_file()
        || opened_metadata.len() != expected_size
        || opened_metadata.len() > INSTALLER_LIMIT
        || is_reparse_metadata(&opened_metadata)
    {
        return Ok(None);
    }

    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("Failed to verify an existing updater artifact: {error}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let final_metadata = file
        .metadata()
        .map_err(|error| format!("Failed to re-inspect the opened updater artifact: {error}"))?;
    if final_metadata.len() != expected_size
        || is_reparse_metadata(&final_metadata)
        || format!("{:x}", hasher.finalize()) != expected_sha256
    {
        return Ok(None);
    }

    Ok(Some(VerifiedInstaller {
        path: path.to_path_buf(),
        _read_lease: file,
    }))
}
