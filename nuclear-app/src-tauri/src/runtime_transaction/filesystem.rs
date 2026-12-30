use crate::file_checks::is_reparse_metadata;
use std::fs::File;
#[cfg(windows)]
use std::fs::OpenOptions;
use std::path::Path;

pub(super) fn ensure_regular_path(path: &Path, directory: bool, label: &str) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("Failed to inspect {label}: {error}"))?;
    if is_reparse_metadata(&metadata) {
        return Err(format!("The {label} is a symbolic link or reparse point."));
    }
    if (directory && !metadata.is_dir()) || (!directory && !metadata.is_file()) {
        return Err(format!("The {label} has an unexpected file type."));
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn verify_opened_lock_identity(opened: &File, path: &Path) -> Result<(), String> {
    use std::os::windows::fs::OpenOptionsExt;

    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    fn identity(file: &File) -> Result<crate::windows_file::FileIdentity, String> {
        crate::windows_file::identity(file)
            .map_err(|error| format!("Failed to identify runtime mutation lock: {error}"))
    }

    let mut options = OpenOptions::new();
    options.read(true);
    options
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let checked = options
        .open(path)
        .map_err(|error| format!("Failed to verify runtime mutation lock path: {error}"))?;
    let checked_metadata = checked
        .metadata()
        .map_err(|error| format!("Failed to inspect verified runtime mutation lock: {error}"))?;
    if !checked_metadata.is_file() || is_reparse_metadata(&checked_metadata) {
        return Err("The verified runtime mutation lock is not a regular file.".into());
    }
    if identity(opened)? != identity(&checked)? {
        return Err("The runtime mutation lock path changed while it was opened.".into());
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn verify_opened_lock_identity(opened: &File, path: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let left = opened
        .metadata()
        .map_err(|error| format!("Failed to inspect opened runtime mutation lock: {error}"))?;
    let right = std::fs::metadata(path)
        .map_err(|error| format!("Failed to verify runtime mutation lock path: {error}"))?;
    if left.dev() == right.dev() && left.ino() == right.ino() {
        Ok(())
    } else {
        Err("The runtime mutation lock path changed while it was opened.".into())
    }
}

#[cfg(not(any(windows, unix)))]
pub(super) fn verify_opened_lock_identity(_opened: &File, _path: &Path) -> Result<(), String> {
    Ok(())
}
