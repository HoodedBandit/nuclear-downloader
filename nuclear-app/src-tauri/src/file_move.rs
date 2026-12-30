//! Same-volume file moves. Only private application metadata may replace an
//! existing file. User downloads must claim a new name in one operation.

#[cfg(windows)]
use crate::windows_file::wide_path;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};

fn replace(source: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(windows)]
    return move_file(source, destination, MOVEFILE_REPLACE_EXISTING);
    #[cfg(not(windows))]
    std::fs::rename(source, destination)
}

pub(crate) fn publish(source: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(windows)]
    return move_file(source, destination, 0);
    #[cfg(not(windows))]
    {
        std::fs::hard_link(source, destination)?;
        // The destination is committed. Normal stage cleanup also removes
        // the source if unlinking it here fails.
        let _ = std::fs::remove_file(source);
        Ok(())
    }
}

#[cfg(windows)]
fn move_file(source: &Path, destination: &Path, flags: u32) -> io::Result<()> {
    let source = wide_path(source)?;
    let destination = wide_path(destination)?;
    // SAFETY: the two owned buffers have a single trailing NUL and outlive
    // this synchronous call. No copy fallback is allowed across volumes.
    let moved = unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            flags | MOVEFILE_WRITE_THROUGH,
        )
    };
    if moved == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// A synced sibling of a private metadata file. Create the cleanup guard
/// only after exclusive creation succeeds, and close the file before moving it.
pub(crate) struct PendingReplacement<'a> {
    destination: &'a Path,
    temporary: PathBuf,
    published: bool,
}

impl<'a> PendingReplacement<'a> {
    pub(crate) fn write(destination: &'a Path, bytes: &[u8]) -> io::Result<Self> {
        let temporary = destination.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)?;
        let pending = Self {
            destination,
            temporary,
            published: false,
        };
        let result = file.write_all(bytes).and_then(|_| file.sync_all());
        drop(file);
        result?;
        Ok(pending)
    }

    pub(crate) fn commit(mut self) -> io::Result<()> {
        // A scanner reading the temporary can block the source with a
        // sharing violation. Windows reports ACCESS_DENIED instead when
        // the existing destination is open. Reuse the synced file.
        let mut delays_ms = [20, 40, 80, 160].into_iter();
        loop {
            let previous = crate::file_checks::regular_file_metadata(self.destination)?;
            let Err(error) = replace(&self.temporary, self.destination) else {
                self.published = true;
                return Ok(());
            };
            let open_destination = cfg!(windows)
                && error.kind() == io::ErrorKind::PermissionDenied
                && previous.is_some_and(|file| !file.permissions().readonly());
            if !open_destination && !crate::file_checks::is_sharing_conflict(&error) {
                return Err(error);
            }
            let Some(ms) = delays_ms.next() else {
                return Err(error);
            };
            std::thread::sleep(std::time::Duration::from_millis(ms));
            if crate::file_checks::regular_file_metadata(&self.temporary)?.is_none() {
                return Err(error);
            }
        }
    }
}

impl Drop for PendingReplacement<'_> {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_file(&self.temporary);
        }
    }
}

/// Validate the managed path before both staging and publication.
pub(crate) fn replace_metadata(
    destination: &Path,
    bytes: &[u8],
    label: &str,
) -> Result<(), String> {
    use crate::file_checks::ensure_no_reparse_components;

    ensure_no_reparse_components(destination)?;
    let pending = PendingReplacement::write(destination, bytes)
        .map_err(|error| format!("Failed to persist {label}: {error}"))?;
    ensure_no_reparse_components(destination)?;
    pending
        .commit()
        .map_err(|error| format!("Failed to publish {label}: {error}"))
}
