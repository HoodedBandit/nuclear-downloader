use crate::app_error::{safe_text, AppError};
use crate::journal::now_ms;
use serde::Serialize;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Take, Write};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

const MAX_LOG_FILES: usize = 5;
const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
const MAX_DIAGNOSTIC_MESSAGE_BYTES: usize = 64 * 1024;
const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const LOG_PREFIX: &str = "diagnostics";

#[derive(Clone)]
pub struct Diagnostics {
    inner: Arc<DiagnosticsInner>,
}

struct DiagnosticsInner {
    directory: PathBuf,
    lock: Mutex<()>,
    #[cfg(test)]
    fail_next_export_after_copy: AtomicBool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DiagnosticRecord<'a> {
    schema_version: u32,
    timestamp_ms: u64,
    level: &'a str,
    event: &'a str,
    correlation_id: &'a str,
    message: String,
}

impl Diagnostics {
    pub fn open_default() -> Result<Self, AppError> {
        let directory = dirs::data_local_dir()
            .ok_or_else(|| AppError::internal("Could not locate per-user application data."))?
            .join(crate::app_paths::USER_DATA_FOLDER)
            .join("diagnostics");
        Self::open(directory)
    }

    pub fn open(directory: PathBuf) -> Result<Self, AppError> {
        fs::create_dir_all(&directory).map_err(|error| {
            AppError::internal("Could not create the diagnostics folder.")
                .with_detail(error.kind().to_string())
        })?;
        let diagnostics = Self {
            inner: Arc::new(DiagnosticsInner {
                directory,
                lock: Mutex::new(()),
                #[cfg(test)]
                fail_next_export_after_copy: AtomicBool::new(false),
            }),
        };
        diagnostics.cleanup_expired();
        Ok(diagnostics)
    }

    pub fn log(&self, level: &str, event: &str, correlation_id: &str, message: &str) {
        let record = DiagnosticRecord {
            schema_version: 1,
            timestamp_ms: now_ms(),
            level,
            event,
            correlation_id,
            message: redact_and_bound(message),
        };
        let Ok(mut line) = serde_json::to_vec(&record) else {
            return;
        };
        line.push(b'\n');
        let Ok(_guard) = self.inner.lock.lock() else {
            return;
        };
        // A log viewer can deny renames while still allowing appends. Skip
        // this best-effort entry and retry rotation on the next event.
        if self.rotate_if_needed(line.len()).is_err() {
            return;
        }
        if let Ok(mut output) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.log_path(0))
        {
            let _ = output.write_all(&line);
        }
    }

    // Capture the file identities and lengths while writers are excluded.
    // Later appends and rotations cannot change this export, and the writer
    // never waits for a slow destination.
    fn export_sources(&self) -> Result<Vec<Take<File>>, AppError> {
        let _guard = self
            .inner
            .lock
            .lock()
            .map_err(|_| AppError::internal("The diagnostics writer is unavailable."))?;
        let mut sources = Vec::with_capacity(MAX_LOG_FILES);
        for index in (0..MAX_LOG_FILES).rev() {
            let source = match File::open(self.log_path(index)) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(AppError::internal("Could not open a diagnostics log.")
                        .with_detail(error.kind().to_string()))
                }
            };
            let length = source.metadata()?.len();
            sources.push(source.take(length));
        }
        Ok(sources)
    }

    pub fn export_to(&self, destination: &Path) -> Result<(), AppError> {
        let reserved = destination.file_name().is_some_and(|name| {
            (0..MAX_LOG_FILES).any(|index| {
                self.log_path(index)
                    .file_name()
                    .is_some_and(|log| log.eq_ignore_ascii_case(name))
            })
        });
        if reserved {
            let parent = destination
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            if parent.canonicalize()? == self.inner.directory.canonicalize()? {
                return Err(AppError::invalid(
                    "Choose a destination outside the active diagnostics logs.",
                ));
            }
        }
        let sources = self.export_sources()?;
        let mut output = open_export_destination(destination).map_err(|error| {
            AppError::new(
                "diagnostics_export_failed",
                "Could not create the diagnostics export file.",
            )
            .with_detail(error.kind().to_string())
        })?;

        let export = (|| -> Result<(), AppError> {
            for mut input in sources {
                std::io::copy(&mut input, &mut output).map_err(|error| {
                    AppError::internal("Could not write the diagnostics export.")
                        .with_detail(error.kind().to_string())
                })?;
                if input.limit() != 0 {
                    return Err(AppError::internal(
                        "A diagnostics log was shortened during export.",
                    ));
                }
                #[cfg(test)]
                if self
                    .inner
                    .fail_next_export_after_copy
                    .swap(false, Ordering::SeqCst)
                {
                    return Err(AppError::internal(
                        "Could not write the diagnostics export.",
                    ));
                }
            }
            output.sync_all().map_err(|error| {
                AppError::internal("Could not flush the diagnostics export.")
                    .with_detail(error.kind().to_string())
            })
        })();
        if export.is_err() {
            discard_failed_export(&output, destination).map_err(|error| {
                AppError::new(
                    "diagnostics_export_cleanup_failed",
                    "Could not remove the incomplete diagnostics export.",
                )
                .with_detail(error.kind().to_string())
                .retryable(true)
            })?;
        }
        export
    }

    pub fn clear(&self) -> Result<(), AppError> {
        let _guard = self
            .inner
            .lock
            .lock()
            .map_err(|_| AppError::internal("The diagnostics writer is unavailable."))?;
        for index in 0..MAX_LOG_FILES {
            let path = self.log_path(index);
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(AppError::new(
                        "diagnostics_clear_failed",
                        "Could not clear every diagnostics log.",
                    )
                    .with_detail(error.kind().to_string()))
                }
            }
        }
        Ok(())
    }

    fn cleanup_expired(&self) {
        let Ok(_guard) = self.inner.lock.lock() else {
            return;
        };
        let now = SystemTime::now();
        for index in 0..MAX_LOG_FILES {
            let path = self.log_path(index);
            let expired = fs::metadata(&path)
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age > RETENTION);
            if expired {
                let _ = fs::remove_file(path);
            }
        }
    }

    fn rotate_if_needed(&self, incoming_bytes: usize) -> std::io::Result<()> {
        if incoming_bytes as u64 > MAX_LOG_BYTES {
            return Err(std::io::Error::from(std::io::ErrorKind::InvalidData));
        }
        match fs::metadata(self.log_path(0)) {
            Ok(meta) if meta.len().saturating_add(incoming_bytes as u64) <= MAX_LOG_BYTES => {
                return Ok(())
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        }

        let _ = fs::remove_file(self.log_path(MAX_LOG_FILES - 1));
        for index in (0..(MAX_LOG_FILES - 1)).rev() {
            let source = self.log_path(index);
            if source.exists() {
                fs::rename(source, self.log_path(index + 1))?;
            }
        }
        Ok(())
    }

    fn log_path(&self, index: usize) -> PathBuf {
        if index == 0 {
            self.inner.directory.join(format!("{LOG_PREFIX}.jsonl"))
        } else {
            self.inner
                .directory
                .join(format!("{LOG_PREFIX}.{index}.jsonl"))
        }
    }
}

fn open_export_destination(destination: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const DELETE_ACCESS: u32 = 0x0001_0000;
        const GENERIC_WRITE_ACCESS: u32 = 0x4000_0000;
        options
            .access_mode(GENERIC_WRITE_ACCESS | DELETE_ACCESS)
            .share_mode(0);
    }
    options.open(destination)
}

#[cfg(windows)]
fn discard_failed_export(output: &File, _destination: &Path) -> std::io::Result<()> {
    crate::windows_file::mark_for_deletion(output)
}

#[cfg(unix)]
fn discard_failed_export(output: &File, destination: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    let opened = output.metadata()?;
    let current = match fs::metadata(destination) {
        Ok(current) => current,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if opened.dev() == current.dev() && opened.ino() == current.ino() {
        fs::remove_file(destination)?;
    }
    Ok(())
}

#[cfg(not(any(windows, unix)))]
fn discard_failed_export(_output: &File, _destination: &Path) -> std::io::Result<()> {
    Ok(())
}

fn redact_and_bound(message: &str) -> String {
    safe_text(message, MAX_DIAGNOSTIC_MESSAGE_BYTES)
}

#[cfg(test)]
mod tests;
