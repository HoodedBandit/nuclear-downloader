//! Inspect the link itself. Following a missing target makes a dangling
//! junction look like a path the caller is free to create.
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::ErrorKind;
use std::path::Path;

pub(crate) fn is_sharing_conflict(error: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION};
        matches!(
            error.raw_os_error().map(|code| code as u32),
            Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
        )
    }
    #[cfg(not(windows))]
    {
        let _ = error;
        false
    }
}

pub(crate) fn is_reparse_metadata(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}

/// Distinguish an absent directory entry from a broken link or an I/O error.
pub(crate) fn metadata_if_present(path: &Path) -> Result<Option<Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("Failed to inspect {}: {error}", path.display())),
    }
}

/// A private state file may be absent but must never be a directory or link.
pub(crate) fn regular_file_metadata(path: &Path) -> std::io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && !is_reparse_metadata(&metadata) => Ok(Some(metadata)),
        Ok(_) => Err(std::io::Error::new(
            ErrorKind::InvalidData,
            "Expected a regular file, not a directory or reparse point.",
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// On Windows deny writes and replacement for the lifetime of the handle
/// and open the final link itself so the caller can verify its metadata.
pub(crate) fn open_for_verification(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        };
        options
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options.open(path)
}

pub(crate) fn is_reparse_or_symlink(path: &Path) -> Result<bool, String> {
    fs::symlink_metadata(path)
        .map(|metadata| is_reparse_metadata(&metadata))
        .map_err(|error| format!("Failed to inspect {}: {error}", path.display()))
}

/// Check ancestors before their children. Allow missing components for
/// callers preparing a new path. Other I/O errors must stop the operation.
/// Callers opening files must still check the handle after opening.
pub(crate) fn ensure_no_reparse_components(path: &Path) -> Result<(), String> {
    let ancestors: Vec<_> = path.ancestors().collect();
    for component in ancestors.into_iter().rev() {
        if metadata_if_present(component)?
            .as_ref()
            .is_some_and(is_reparse_metadata)
        {
            return Err(format!(
                "Path traverses a symbolic link or reparse point: {}",
                component.display()
            ));
        }
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn require_free_space(path: &Path, required: u64, label: &str) -> Result<(), String> {
    let available = crate::windows_file::free_space_bytes(path)
        .map_err(|error| format!("Failed to determine free space for {label}: {error}"))?;
    if available < required {
        return Err(format!(
            "{label} requires {required} bytes, but only {available} bytes are available."
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn require_free_space(_path: &Path, _required: u64, _label: &str) -> Result<(), String> {
    Ok(())
}
