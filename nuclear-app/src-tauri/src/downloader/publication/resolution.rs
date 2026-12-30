use crate::bounded_read::{read_bounded, BoundedReadError};
use crate::downloader::command_args::FINAL_OUTPUT_RECORD_NAME;
use crate::file_checks::is_reparse_metadata;
use crate::models::MediaSelection;
use serde::Deserialize;
use std::path::{Path, PathBuf};

pub(super) const MAX_FINAL_OUTPUT_RECORD_BYTES: u64 = 64 * 1024;

#[cfg(test)]
thread_local! {
    pub(super) static TEST_FINAL_OUTPUT_RECORD_READ_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FinalOutputRecord {
    schema_version: u8,
    filepath: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    extractor_key: Option<String>,
}

#[derive(Debug)]
pub(in crate::downloader) struct StagedOutputError {
    pub(in crate::downloader) code: &'static str,
    pub(in crate::downloader) message: String,
}

pub(super) fn final_output_record_path(staging_dir: &Path) -> PathBuf {
    staging_dir.join(FINAL_OUTPUT_RECORD_NAME)
}

impl StagedOutputError {
    fn invalid_record(message: impl Into<String>) -> Self {
        Self {
            code: "staging_output_record_invalid",
            message: message.into(),
        }
    }

    fn invalid_path(message: String) -> Self {
        Self {
            code: "path_escape",
            message,
        }
    }
}

fn require_regular_media(path: &Path, label: &str) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("Failed to inspect {label} output: {error}"))?;
    if !metadata.is_file() || is_reparse_metadata(&metadata) {
        return Err("Downloader output was not a regular non-reparse file.".into());
    }
    Ok(())
}

fn validate_staged_file(path: &Path, staging_dir: &Path) -> Result<PathBuf, String> {
    require_regular_media(path, "reported")?;
    let canonical_stage = staging_dir
        .canonicalize()
        .map_err(|error| format!("Failed to resolve staging folder: {error}"))?;
    let canonical_path = path
        .canonicalize()
        .map_err(|error| format!("Failed to resolve staged output: {error}"))?;
    if canonical_path == canonical_stage || !canonical_path.starts_with(&canonical_stage) {
        return Err("Downloader reported a path outside its staging folder.".into());
    }
    require_regular_media(&canonical_path, "staged")?;
    Ok(canonical_path)
}

pub(in crate::downloader) fn resolve_staged_output(
    staging_dir: &Path,
    selection: Option<&MediaSelection>,
    expected_media_id: Option<&str>,
) -> Result<PathBuf, StagedOutputError> {
    let record_path = final_output_record_path(staging_dir);
    match std::fs::symlink_metadata(&record_path) {
        Ok(metadata) => resolve_recorded_output(
            &record_path,
            &metadata,
            staging_dir,
            selection,
            expected_media_id,
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if selection.is_some() || expected_media_id.is_some() {
                Err(StagedOutputError::invalid_record(
                    "Media completed without an output identity record.",
                ))
            } else {
                resolve_unambiguous_fallback(staging_dir)
            }
        }
        Err(error) => Err(StagedOutputError::invalid_record(format!(
            "Failed to inspect downloader output record: {error}"
        ))),
    }
}

pub(super) fn resolve_recorded_output(
    record_path: &Path,
    metadata: &std::fs::Metadata,
    staging_dir: &Path,
    selection: Option<&MediaSelection>,
    expected_media_id: Option<&str>,
) -> Result<PathBuf, StagedOutputError> {
    let bytes =
        read_output_record(record_path, metadata).map_err(StagedOutputError::invalid_record)?;
    let record = parse_output_record(&bytes).map_err(StagedOutputError::invalid_record)?;
    validate_output_identity(&record, selection, expected_media_id)?;
    validate_staged_file(Path::new(&record.filepath), staging_dir)
        .map_err(StagedOutputError::invalid_path)
}

fn validate_record_metadata(metadata: &std::fs::Metadata) -> Result<(), String> {
    if !metadata.is_file() || is_reparse_metadata(metadata) {
        return Err("Downloader output record was not a regular non-reparse file.".into());
    }
    if metadata.len() > MAX_FINAL_OUTPUT_RECORD_BYTES {
        return Err(record_size_error());
    }
    Ok(())
}

fn record_size_error() -> String {
    format!("Downloader output record exceeded the {MAX_FINAL_OUTPUT_RECORD_BYTES}-byte limit.")
}

fn read_output_record(path: &Path, metadata: &std::fs::Metadata) -> Result<Vec<u8>, String> {
    validate_record_metadata(metadata)?;
    let mut options = std::fs::OpenOptions::new();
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
    let mut file = options
        .open(path)
        .map_err(|error| format!("Failed to read downloader output record: {error}"))?;
    let opened = file
        .metadata()
        .map_err(|error| format!("Failed to inspect opened downloader output record: {error}"))?;
    validate_record_metadata(&opened)?;
    let result = read_bounded(&mut file, MAX_FINAL_OUTPUT_RECORD_BYTES);
    #[cfg(test)]
    TEST_FINAL_OUTPUT_RECORD_READ_BYTES.with(|bytes| {
        bytes.set(std::io::Seek::stream_position(&mut file).unwrap() as usize);
    });
    result.map_err(|error| match error {
        BoundedReadError::LimitExceeded => record_size_error(),
        _ => format!("Failed to read downloader output record: {error}"),
    })
}

fn parse_output_record(bytes: &[u8]) -> Result<FinalOutputRecord, String> {
    let text =
        std::str::from_utf8(bytes).map_err(|_| "Downloader output record was not valid UTF-8.")?;
    let mut records = text.lines().filter(|line| !line.trim().is_empty());
    let line = records
        .next()
        .ok_or("Downloader output record was empty.")?;
    if records.next().is_some() {
        return Err("Downloader output record contained multiple entries.".into());
    }
    let record: FinalOutputRecord = serde_json::from_str(line)
        .map_err(|error| format!("Downloader output record was malformed: {error}"))?;
    if record.schema_version != 1 {
        return Err(format!(
            "Downloader output record used unsupported schema version {}.",
            record.schema_version
        ));
    }
    if record.filepath.trim().is_empty() {
        return Err("Downloader output record did not contain a filepath.".into());
    }
    Ok(record)
}

fn validate_output_identity(
    record: &FinalOutputRecord,
    selection: Option<&MediaSelection>,
    expected_media_id: Option<&str>,
) -> Result<(), StagedOutputError> {
    if expected_media_id.is_some_and(|expected| record.id.as_deref() != Some(expected)) {
        return Err(StagedOutputError {
            code: "staging_output_identity_mismatch",
            message: "Downloader output identity did not match the expected media.".to_string(),
        });
    }
    if selection.is_some_and(|selection| {
        record.id.as_deref() != Some(crate::downloader::embedded::media_id(selection))
            || record.extractor_key.as_deref() != Some(selection.extractor_key.as_str())
    }) {
        return Err(StagedOutputError {
            code: "staging_output_identity_mismatch",
            message: "Downloader output identity did not match the selected media.".to_string(),
        });
    }
    Ok(())
}

fn resolve_unambiguous_fallback(staging_dir: &Path) -> Result<PathBuf, StagedOutputError> {
    let entries = std::fs::read_dir(staging_dir).map_err(|error| StagedOutputError {
        code: "staging_failed",
        message: format!("Failed to inspect staged downloader output: {error}"),
    })?;
    let mut first = None;
    let mut count = 0usize;
    for entry in entries {
        let entry = entry.map_err(|error| StagedOutputError {
            code: "staging_failed",
            message: format!("Failed to inspect a staged downloader entry: {error}"),
        })?;
        let path = entry.path();
        const MEDIA_EXTENSIONS: &[&str] = &[
            "mp4", "mkv", "webm", "mov", "m4a", "mp3", "flac", "wav", "aac", "opus", "ogg", "ts",
        ];
        let Some(extension) = path.extension() else {
            continue;
        };
        if !MEDIA_EXTENSIONS
            .iter()
            .any(|ext| extension.eq_ignore_ascii_case(ext))
        {
            continue;
        }
        let metadata = entry.metadata().map_err(|error| StagedOutputError {
            code: "staging_failed",
            message: format!("Failed to inspect staged media candidate: {error}"),
        })?;
        if metadata.is_file() && !is_reparse_metadata(&metadata) {
            first.get_or_insert(path);
            count += 1;
        }
    }

    match first {
        None => Err(StagedOutputError {
            code: "staging_failed",
            message: "Download completed but no staged media file was found.".to_string(),
        }),
        Some(path) if count == 1 => {
            validate_staged_file(&path, staging_dir).map_err(StagedOutputError::invalid_path)
        }
        Some(_) => Err(StagedOutputError {
            code: "staging_output_ambiguous",
            message: format!(
                "Download completed without an output record and left {count} staged media files."
            ),
        }),
    }
}
