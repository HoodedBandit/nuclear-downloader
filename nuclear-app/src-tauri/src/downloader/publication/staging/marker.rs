//! Write and verify the ownership proof required before removing a stage.
//! Keep the newly created handle available to roll back partial writes.
use super::STAGING_MARKER_NAME;
use crate::bounded_read::{read_bounded, BoundedReadError};
use crate::file_checks::is_reparse_metadata;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Seek, Write};
use std::path::Path;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};

const MAX_STAGING_MARKER_BYTES: u64 = 4 * 1024;

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Marker<'a> {
    schema_version: u8,
    owner: &'a str,
    operation_id: &'a str,
}

impl<'a> Marker<'a> {
    fn new(operation_id: &'a str) -> Self {
        Self {
            schema_version: 1,
            owner: "nuclear-downloader",
            operation_id,
        }
    }
}

pub(super) fn initialize(
    directory: &Path,
    operation_id: &str,
    retained: &mut Option<File>,
) -> Result<(), String> {
    #[cfg(test)]
    super::TEST_MARKER_INITIALIZATION_FAILURE.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook(directory)?;
        }
        Ok::<(), String>(())
    })?;
    let bytes =
        serde_json::to_vec(&Marker::new(operation_id)).map_err(|error| error.to_string())?;
    let file = retained.insert(open_new_staging_marker(
        &directory.join(STAGING_MARKER_NAME),
    )?);
    #[cfg(test)]
    if super::TEST_PARTIAL_MARKER_WRITE_FAILURE.with(|failure| failure.replace(false)) {
        file.write_all(b"{")
            .map_err(|error| format!("Failed to inject a partial marker write: {error}"))?;
        return Err("forced partial marker write failure".into());
    }
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("Failed to write staging ownership marker: {error}"))?;
    verify_opened_staging_marker(file, directory, operation_id, true)
}

pub(super) fn open_new_staging_marker(path: &Path) -> Result<File, String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::{
            Foundation::{GENERIC_READ, GENERIC_WRITE},
            Storage::FileSystem::DELETE,
        };
        options
            .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options
        .open(path)
        .map_err(|error| format!("Failed to create staging ownership marker: {error}"))
}

pub(super) fn verify(
    path: &Path,
    expected_operation_id: &str,
    require_operation_name: bool,
) -> Result<(), String> {
    let marker_path = path.join(STAGING_MARKER_NAME);
    let mut marker_file = open_staging_marker(&marker_path)?;
    verify_opened_staging_marker(
        &mut marker_file,
        path,
        expected_operation_id,
        require_operation_name,
    )
}

fn verify_opened_staging_marker(
    marker_file: &mut File,
    directory: &Path,
    expected_operation_id: &str,
    require_operation_name: bool,
) -> Result<(), String> {
    let marker_path = directory.join(STAGING_MARKER_NAME);
    marker_file
        .rewind()
        .map_err(|_| "Staging ownership marker could not be read.")?;
    let bytes =
        read_bounded(marker_file, MAX_STAGING_MARKER_BYTES).map_err(|error| match error {
            BoundedReadError::LimitExceeded => "Staging ownership marker exceeded the 4 KiB limit.",
            _ => "Staging ownership marker could not be read.",
        })?;
    verify_opened_marker_identity(marker_file, &marker_path)?;
    let marker: Marker<'_> =
        serde_json::from_slice(&bytes).map_err(|_| "Staging ownership marker was invalid.")?;
    let directory_id = directory.file_name().and_then(|name| name.to_str());
    if marker != Marker::new(expected_operation_id)
        || (require_operation_name && directory_id != Some(expected_operation_id))
    {
        return Err("Staging ownership marker was not recognized.".to_string());
    }
    Ok(())
}

fn open_staging_marker(path: &Path) -> Result<File, String> {
    let path_metadata = std::fs::symlink_metadata(path)
        .map_err(|_| "Staging folder did not contain an ownership marker.".to_string())?;
    if !path_metadata.is_file() || is_reparse_metadata(&path_metadata) {
        return Err("Staging ownership marker was not a regular non-reparse file.".into());
    }

    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options
        .open(path)
        .map_err(|_| "Staging folder did not contain an ownership marker.".to_string())?;
    let opened_metadata = file
        .metadata()
        .map_err(|_| "Staging ownership marker could not be inspected.".to_string())?;
    if !opened_metadata.is_file() || is_reparse_metadata(&opened_metadata) {
        return Err("Staging ownership marker was not a regular non-reparse file.".into());
    }
    verify_opened_marker_identity(&file, path)?;
    Ok(file)
}

#[cfg(windows)]
pub(super) fn verify_opened_marker_identity(opened: &File, path: &Path) -> Result<(), String> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_WRITE};

    fn identity(file: &File) -> Result<crate::windows_file::FileIdentity, String> {
        crate::windows_file::identity(file)
            .map_err(|_| "Staging ownership marker identity could not be verified.".to_string())
    }

    let current_metadata = std::fs::symlink_metadata(path)
        .map_err(|_| "Staging ownership marker path changed while it was open.".to_string())?;
    if !current_metadata.is_file() || is_reparse_metadata(&current_metadata) {
        return Err("Staging ownership marker path changed while it was open.".into());
    }
    let mut options = std::fs::OpenOptions::new();
    // This short-lived comparison handle shares all access so it can coexist
    // with the retained writer/delete handle. The retained handle's narrower
    // share mode still prevents external mutation or replacement.
    options
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let current = options
        .open(path)
        .map_err(|_| "Staging ownership marker path changed while it was open.".to_string())?;
    let current_metadata = current
        .metadata()
        .map_err(|_| "Staging ownership marker path changed while it was open.".to_string())?;
    if !current_metadata.is_file()
        || is_reparse_metadata(&current_metadata)
        || identity(opened)? != identity(&current)?
    {
        return Err("Staging ownership marker path changed while it was open.".into());
    }
    Ok(())
}

#[cfg(unix)]
fn verify_opened_marker_identity(opened: &File, path: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;

    let current_path_metadata = std::fs::symlink_metadata(path)
        .map_err(|_| "Staging ownership marker path changed while it was open.".to_string())?;
    if !current_path_metadata.is_file() || is_reparse_metadata(&current_path_metadata) {
        return Err("Staging ownership marker path changed while it was open.".into());
    }
    let opened_metadata = opened
        .metadata()
        .map_err(|_| "Staging ownership marker identity could not be verified.".to_string())?;
    let current_metadata = std::fs::metadata(path)
        .map_err(|_| "Staging ownership marker path changed while it was open.".to_string())?;
    if opened_metadata.dev() != current_metadata.dev()
        || opened_metadata.ino() != current_metadata.ino()
    {
        return Err("Staging ownership marker path changed while it was open.".into());
    }
    Ok(())
}

#[cfg(not(any(windows, unix)))]
fn verify_opened_marker_identity(_opened: &File, path: &Path) -> Result<(), String> {
    let current_metadata = std::fs::symlink_metadata(path)
        .map_err(|_| "Staging ownership marker path changed while it was open.".to_string())?;
    if !current_metadata.is_file() || is_reparse_metadata(&current_metadata) {
        return Err("Staging ownership marker path changed while it was open.".into());
    }
    Ok(())
}
