use super::ownership::owner_record_path;
use crate::file_checks::{ensure_no_reparse_components, is_reparse_metadata, metadata_if_present};
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use tokio::fs;

const UPDATE_DIRECTORY_NAME: &str = "updater";
pub(in crate::updater) const UPDATE_LOCK_FILE_NAME: &str = "update.lock";

/// Holds an open, non-shareable file on Windows. A crashed process releases the
/// OS handle, so a stale marker cannot permanently wedge the updater.
pub(in crate::updater) struct UpdateDirectoryLock {
    _file: std::fs::File,
}

impl UpdateDirectoryLock {
    pub(in crate::updater) fn acquire(directory: &Path) -> Result<Self, String> {
        ensure_no_reparse_components(directory)?;
        std::fs::create_dir_all(directory)
            .map_err(|error| format!("Failed to create update temp folder: {error}"))?;
        ensure_no_reparse_components(directory)?;
        let directory_metadata = std::fs::symlink_metadata(directory)
            .map_err(|error| format!("Failed to inspect update temp folder: {error}"))?;
        if !directory_metadata.is_dir() || is_reparse_metadata(&directory_metadata) {
            return Err("The updater directory must be a regular non-reparse directory.".into());
        }
        let path = directory.join(UPDATE_LOCK_FILE_NAME);
        if let Some(metadata) = metadata_if_present(&path)? {
            if !metadata.is_file() || is_reparse_metadata(&metadata) {
                return Err("The updater lock must be a regular non-reparse file.".into());
            }
        }
        let mut options = OpenOptions::new();
        options.create(true).write(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
            options
                .share_mode(0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        let file = options.open(&path).map_err(|error| {
            format!("Another updater process owns the update directory: {error}")
        })?;
        ensure_no_reparse_components(&path)?;
        let metadata = file
            .metadata()
            .map_err(|error| format!("Failed to inspect updater lock: {error}"))?;
        if !metadata.is_file() || is_reparse_metadata(&metadata) {
            return Err("The opened updater lock must be a regular non-reparse file.".into());
        }
        Ok(Self { _file: file })
    }
}

pub(in crate::updater) fn updater_directory() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(crate::app_paths::TOOL_DATA_FOLDER)
        .join(UPDATE_DIRECTORY_NAME)
}

pub(in crate::updater) async fn cleanup_file_if_exists(path: &Path) {
    if let Ok(metadata) = fs::symlink_metadata(path).await {
        if metadata.is_file()
            && !is_reparse_metadata(&metadata)
            && ensure_no_reparse_components(path).is_ok()
        {
            let _ = fs::remove_file(path).await;
        }
    }
}

pub(in crate::updater) async fn cleanup_current_artifact(path: &Path) {
    cleanup_file_if_exists(path).await;
    // Keep ownership proof while the artifact remains or cannot be inspected,
    // so a later cleanup pass can retry without treating it as unrelated data.
    if !matches!(
        fs::symlink_metadata(path).await,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    ) {
        return;
    }
    if let Ok(record_path) = owner_record_path(path) {
        cleanup_file_if_exists(&record_path).await;
    }
}
