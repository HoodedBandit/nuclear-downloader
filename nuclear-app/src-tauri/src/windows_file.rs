//! Windows path encoding and handle operations shared by filesystem owners.
//! Callers choose access, sharing, path validation and cleanup policy.
//! This module never opens or removes a path by name.

use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use windows_sys::Win32::Storage::FileSystem::{
    FileDispositionInfo, GetFileInformationByHandle, SetFileInformationByHandle,
    BY_HANDLE_FILE_INFORMATION, FILE_DISPOSITION_INFO,
};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct FileIdentity {
    volume: u32,
    index: u64,
}

pub(crate) fn identity(file: &File) -> io::Result<FileIdentity> {
    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the borrowed File keeps its handle valid, and the output has the
    // SDK-defined layout and remains alive for the complete call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut information) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(FileIdentity {
        volume: information.dwVolumeSerialNumber,
        index: (u64::from(information.nFileIndexHigh) << 32) | u64::from(information.nFileIndexLow),
    })
}

/// Requests deletion of the exact opened object when its last handle closes.
/// The caller must have opened it with DELETE access and proved its ownership.
/// Windows rejects directory deletion if the directory is no longer empty.
pub(crate) fn mark_for_deletion(file: &File) -> io::Result<()> {
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: File owns a live handle, and the SDK-defined disposition structure
    // stays valid for this synchronous call. No path is looked up again.
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const disposition).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    } == 0
    {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(crate) fn wide_path(path: &Path) -> io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;

    if path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Path contains a NUL character.",
        ));
    }
    Ok(path.as_os_str().encode_wide().chain(Some(0)).collect())
}

/// Return bytes available to the current user, respecting volume quotas.
pub(crate) fn free_space_bytes(path: &Path) -> io::Result<u64> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let path = wide_path(path)?;
    let mut available = 0;
    // SAFETY: the terminated path and writable u64 live through the call.
    // The two optional totals are not requested.
    let result = unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(available)
    }
}

/// NTFS junctions exercise directory reparse handling on developer machines
/// where creating a symbolic link requires privileges the tests do not have.
#[cfg(test)]
pub(crate) fn test_directory_link(target: &Path, link: &Path) {
    use std::os::windows::{fs::symlink_dir, process::CommandExt};

    if symlink_dir(target, link).is_ok() {
        return;
    }
    let result = std::process::Command::new("cmd.exe")
        .args(["/D", "/V:OFF", "/C"])
        .raw_arg(r#"mklink /J "%ND_TEST_LINK%" "%ND_TEST_TARGET%""#)
        .env("ND_TEST_LINK", link)
        .env("ND_TEST_TARGET", target)
        .output()
        .expect("start junction fixture");
    assert!(result.status.success(), "create junction: {result:?}");
}
