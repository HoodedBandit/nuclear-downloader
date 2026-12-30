//! Prefer private storage without turning publication into a cross-volume copy.
//! Only a parent we marked when creating it can be removed, and only when empty.
use super::{
    is_reparse_metadata, marker::open_new_staging_marker, NewStagingDirectoryLease,
    STAGING_MARKER_NAME,
};
use std::io::Write;
use std::path::{Path, PathBuf};

const ROOT_OWNER: &[u8] = b"nuclear-downloader staging root v1\n";

// Serializes the short create-child / retire-parent transitions, never transfers.
pub(super) static ROOT_CHANGE: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) fn private_parent() -> Option<PathBuf> {
    let path = dirs::data_local_dir()?.join(crate::app_paths::USER_DATA_FOLDER);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    (meta.is_dir() && !is_reparse_metadata(&meta)).then_some(path)
}

pub(in crate::downloader) fn choose_parent(
    destination: &Path,
    private: Option<PathBuf>,
) -> PathBuf {
    private
        .filter(
            |candidate| matches!((volume(destination),volume(candidate)),(Some(a),Some(b)) if a==b),
        )
        .unwrap_or_else(|| destination.to_owned())
}

#[cfg(windows)]
fn volume(path: &Path) -> Option<[u16; 64]> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
    };
    let name = crate::windows_file::wide_path(path).ok()?;
    let mut mount = vec![0u16; 32768];
    let mut guid = [0u16; 64];
    // SAFETY: the input is nul-terminated and both Windows output lengths are
    // in UTF-16 units. Only a successful call supplies a mount point.
    unsafe {
        if GetVolumePathNameW(name.as_ptr(), mount.as_mut_ptr(), mount.len() as u32) == 0
            || GetVolumeNameForVolumeMountPointW(
                mount.as_ptr(),
                guid.as_mut_ptr(),
                guid.len() as u32,
            ) == 0
        {
            return None;
        }
    }
    Some(guid)
}
#[cfg(not(windows))]
fn volume(_path: &Path) -> Option<u64> {
    None
}

pub(super) fn initialize(path: &Path) -> Result<(), String> {
    let lease = NewStagingDirectoryLease::open(path)?;
    let mut marker = None;
    let result = (|| {
        mark_hidden(path)?;
        let file = marker.insert(open_new_staging_marker(&path.join(STAGING_MARKER_NAME))?);
        file.write_all(ROOT_OWNER)
            .and_then(|_| file.sync_all())
            .map_err(|e| format!("Could not mark staging root: {e}"))
    })();
    if let Err(error) = result {
        let _ = lease.rollback(marker);
        return Err(error);
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn retire_if_empty(root: &Path) -> Result<(), String> {
    use std::io::Read;
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    };
    // Existing, unmarked and legacy parents are never claimed. Extra entries
    // include concurrent jobs, foreign files and quarantined data.
    let marker = root.join(STAGING_MARKER_NAME);
    let Ok(meta) = std::fs::symlink_metadata(&marker) else {
        return Ok(());
    };
    if !meta.is_file() || is_reparse_metadata(&meta) || meta.len() != ROOT_OWNER.len() as u64 {
        return Ok(());
    }
    let mut entries = std::fs::read_dir(root).map_err(|e| e.to_string())?;
    if !matches!(entries.next(), Some(Ok(entry)) if entry.file_name()==STAGING_MARKER_NAME)
        || entries.next().is_some()
    {
        return Ok(());
    }
    drop(entries);
    let lease = NewStagingDirectoryLease::open(root)?;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .access_mode(0x80000000 | DELETE)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&marker)
        .map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || is_reparse_metadata(&meta) || meta.len() != ROOT_OWNER.len() as u64 {
        return Ok(());
    }
    let mut bytes = [0u8; ROOT_OWNER.len()];
    file.read_exact(&mut bytes).map_err(|e| e.to_string())?;
    if bytes != ROOT_OWNER {
        return Ok(());
    }
    lease.rollback(Some(file))
}
#[cfg(not(windows))]
pub(super) fn retire_if_empty(_root: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(windows)]
fn mark_hidden(path: &Path) -> Result<(), String> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, INVALID_FILE_ATTRIBUTES,
    };

    let wide = crate::windows_file::wide_path(path)
        .map_err(|error| format!("Invalid staging root: {error}"))?;
    // SAFETY: wide is an owned, nul-terminated buffer for both synchronous calls.
    let attributes = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attributes == INVALID_FILE_ATTRIBUTES
        || (attributes & FILE_ATTRIBUTE_HIDDEN == 0
            && unsafe { SetFileAttributesW(wide.as_ptr(), attributes | FILE_ATTRIBUTE_HIDDEN) }
                == 0)
    {
        return Err(format!(
            "Failed to hide staging root: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
fn mark_hidden(_path: &Path) -> Result<(), String> {
    Ok(())
}
