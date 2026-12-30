use crate::downloader::naming::suffixed_output_path;
use crate::downloader::process::DownloadJob;
use crate::downloader::validation::MAX_ACTIONABLE_FIELD_BYTES;
use std::collections::HashSet;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

const MAX_OUTPUT_SUFFIX: usize = 9_999;
const SCAN_AFTER_COLLISIONS: usize = 8;
const MAX_DIRECTORY_ENTRIES: usize = 2_048;

pub(in crate::downloader) async fn publish_staged_output(
    staged_output: &Path,
    desired_path: &Path,
    job: Option<&DownloadJob>,
) -> Result<PathBuf, String> {
    validate_publishable_output_path(desired_path)?;
    let source = staged_output.to_owned();
    let destination = desired_path.to_owned();
    let job = job.cloned();
    // Await the whole operation, including the final move, before the owner
    // cleans the stage. Even collision retries can block on a network drive.
    tokio::task::spawn_blocking(move || publish(&source, &destination, job.as_ref()))
        .await
        .map_err(|error| format!("Output publication task failed: {error}"))?
}

fn publish(
    staged_output: &Path,
    desired_path: &Path,
    job: Option<&DownloadJob>,
) -> Result<PathBuf, String> {
    // A scanner can briefly hold either a write or a delete lock. Share
    // one delay budget across the entire save, including name collisions.
    let mut delays = [30, 80, 160, 320].into_iter();
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let staged_file = retry_if_busy(job, &mut delays, || options.open(staged_output))
        .map_err(|error| format!("Failed to open staged output: {error}"))?;
    let metadata = staged_file
        .metadata()
        .map_err(|error| format!("Failed to inspect staged output: {error}"))?;
    if !metadata.is_file()
        || metadata.len() == 0
        || crate::file_checks::is_reparse_metadata(&metadata)
    {
        return Err("The downloaded file was empty or was not a regular file.".into());
    }
    staged_file
        .sync_all()
        .map_err(|error| format!("Failed to flush staged output: {error}"))?;
    drop(staged_file);

    let occupied = std::cell::LazyCell::new(|| existing_names(desired_path, job));
    for suffix in 1..=MAX_OUTPUT_SUFFIX {
        check_cancelled(job).map_err(|error| error.to_string())?;
        let candidate = suffixed_output_path(desired_path, suffix);
        validate_publishable_output_path(&candidate)?;
        // Common names need only a move. In a dense series skip known
        // siblings but never treat a missing name as a reservation.
        if suffix > SCAN_AFTER_COLLISIONS
            && (candidate
                .file_name()
                .is_some_and(|name| occupied.contains(name))
                || candidate.symlink_metadata().is_ok())
        {
            continue;
        }
        let result = retry_if_busy(job, &mut delays, || {
            crate::file_move::publish(staged_output, &candidate)
        });
        match result {
            Ok(()) => return Ok(candidate),
            Err(error)
                if error.kind() == io::ErrorKind::AlreadyExists
                    || (error.kind() != io::ErrorKind::Interrupted
                        && candidate.symlink_metadata().is_ok()) =>
            {
                continue
            }
            Err(error) => {
                return Err(format!("Failed to publish output: {error}"));
            }
        }
    }

    Err("Could not allocate a unique output filename.".into())
}

// Directory listings are optional hints. Bound the scan even when the
// destination contains millions of unrelated files or denies listing.
fn existing_names(desired: &Path, job: Option<&DownloadJob>) -> HashSet<OsString> {
    let Some(entries) = desired.parent().and_then(|dir| std::fs::read_dir(dir).ok()) else {
        return HashSet::new();
    };
    let prefix = desired.file_stem().unwrap_or_default().as_encoded_bytes();
    entries
        .take(MAX_DIRECTORY_ENTRIES)
        .take_while(|_| !job.is_some_and(DownloadJob::is_cancelled))
        .flatten()
        .map(|entry| entry.file_name())
        .filter(|name| name.as_encoded_bytes().starts_with(prefix))
        .collect()
}

fn check_cancelled(job: Option<&DownloadJob>) -> io::Result<()> {
    if job.is_some_and(DownloadJob::is_cancelled) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Publishing was cancelled.",
        ))
    } else {
        Ok(())
    }
}

// Called on the blocking pool, with no state or queue lock held.
fn retry_if_busy<T>(
    job: Option<&DownloadJob>,
    delays_ms: &mut impl Iterator<Item = u64>,
    mut operation: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    loop {
        check_cancelled(job)?;
        match operation() {
            Err(error) if crate::file_checks::is_sharing_conflict(&error) => {
                let Some(delay) = delays_ms.next() else {
                    return Err(error);
                };
                std::thread::sleep(std::time::Duration::from_millis(delay));
            }
            result => return result,
        }
    }
}

fn validate_publishable_output_path(path: &Path) -> Result<(), String> {
    if path.to_string_lossy().len() > MAX_ACTIONABLE_FIELD_BYTES {
        Err("Published output path exceeds the 4 KiB metadata limit.".to_string())
    } else {
        Ok(())
    }
}
