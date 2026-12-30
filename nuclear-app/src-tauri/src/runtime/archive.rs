use super::emit_runtime_progress;
use super::manifest::RUNTIME_ENTRY_SIZE_LIMIT;
use super::release::{RuntimeAssetSelection, RUNTIME_ARCHIVE_LIMIT};
use crate::file_checks::require_free_space;
use crate::file_checks::{
    ensure_no_reparse_components, is_reparse_metadata, open_for_verification,
};
use crate::lifecycle::{UpdateRunError, UpdateTaskContext};
use crate::notifications::RuntimeProgressSink;
use crate::updater::transfer::{self, SignedDownload};
use reqwest::Client;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use tokio::fs;
use zip::read::ZipFile;
use zip::ZipArchive;

const RUNTIME_EXPANDED_LIMIT: u64 = 4 * 1024 * 1024 * 1024;
const RUNTIME_ENTRY_LIMIT: usize = 128;
const RUNTIME_DEPTH_LIMIT: usize = 4;
const RUNTIME_COMPRESSION_RATIO_LIMIT: u64 = 200;

pub(super) async fn download_archive(
    progress: &RuntimeProgressSink,
    client: &Client,
    selection: &RuntimeAssetSelection,
    archive_path: &Path,
    context: &UpdateTaskContext,
) -> Result<(), UpdateRunError> {
    context.check_cancelled()?;
    let parent = archive_path
        .parent()
        .ok_or("Runtime archive has no parent directory.")?;
    require_free_space(parent, selection.archive_size, "Runtime download")?;
    let response =
        transfer::request(client, &selection.archive_url, "runtime archive", context).await?;
    let transfer = SignedDownload::new(
        response,
        "runtime archive",
        selection.archive_size,
        &selection.archive_sha256,
    )?;
    context.check_cancelled()?;
    ensure_no_reparse_components(parent)?;
    let file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(archive_path)
        .await
        .map_err(|error| format!("Failed to create runtime archive file: {error}"))?;
    transfer
        .save(file, context, |downloaded| {
            emit_runtime_progress(
                progress,
                "downloading",
                Some(selection.version.clone()),
                downloaded,
                Some(selection.archive_size),
                Some(format!("Downloading {}.", selection.archive_name)),
            );
        })
        .await
}

pub(super) fn extract_runtime_zip(
    archive_path: &Path,
    staging_dir: &Path,
    check_cancelled: &dyn Fn() -> Result<(), UpdateRunError>,
) -> Result<PathBuf, UpdateRunError> {
    check_cancelled()?;
    if staging_dir
        .try_exists()
        .map_err(|error| format!("Failed to inspect runtime staging: {error}"))?
    {
        return Err("Runtime extraction staging already exists; refusing to overwrite it.".into());
    }
    let staging_parent = staging_dir
        .parent()
        .ok_or("Runtime staging path has no parent.")?;
    ensure_no_reparse_components(staging_parent)?;
    ensure_no_reparse_components(archive_path)?;
    let file = open_for_verification(archive_path)
        .map_err(|error| format!("Failed to open runtime archive: {error}"))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("Failed to inspect runtime archive: {error}"))?;
    if !metadata.is_file()
        || is_reparse_metadata(&metadata)
        || metadata.len() > RUNTIME_ARCHIVE_LIMIT
    {
        return Err("Runtime archive must be a bounded regular file.".into());
    }
    let mut archive = ZipArchive::new(file)
        .map_err(|error| format!("Failed to read runtime archive: {error}"))?;
    let (paths, expanded_total) = inspect_archive(&mut archive, check_cancelled)?;
    require_free_space(staging_parent, expanded_total, "Runtime extraction")?;
    check_cancelled()?;
    std::fs::create_dir(staging_dir)
        .map_err(|error| format!("Failed to create runtime staging folder: {error}"))?;
    ensure_no_reparse_components(staging_dir)?;

    let mut buffer = [0_u8; 64 * 1024];
    for (index, path) in paths.into_iter().enumerate() {
        check_cancelled()?;
        let mut entry = archive
            .by_index(index)
            .map_err(|error| format!("Failed to read runtime archive entry: {error}"))?;
        let output_path = staging_dir.join(path);
        if entry.is_dir() {
            ensure_runtime_directory(&output_path)?;
        } else {
            let parent = output_path.parent().ok_or("Runtime file has no parent.")?;
            ensure_runtime_directory(parent)?;
            extract_file(&mut entry, &output_path, &mut buffer, check_cancelled)?;
        }
    }
    check_cancelled()?;
    Ok(staging_dir.to_owned())
}

// Reject the entire directory before creating the destination. Keep the
// validated relative paths in ZIP order so extraction never reparses a name.
fn inspect_archive(
    archive: &mut ZipArchive<File>,
    check_cancelled: &dyn Fn() -> Result<(), UpdateRunError>,
) -> Result<(Vec<PathBuf>, u64), UpdateRunError> {
    if archive.len() > RUNTIME_ENTRY_LIMIT {
        return Err(format!(
            "Runtime archive contains {} entries; the limit is {RUNTIME_ENTRY_LIMIT}.",
            archive.len()
        )
        .into());
    }
    let mut expanded_total = 0u64;
    let mut paths = Vec::with_capacity(archive.len());
    let mut directory_flags = HashMap::with_capacity(archive.len());
    let mut manifest_count = 0usize;
    for index in 0..archive.len() {
        check_cancelled()?;
        let entry = archive
            .by_index(index)
            .map_err(|error| format!("Failed to inspect runtime archive entry: {error}"))?;
        let relative = entry
            .enclosed_name()
            .ok_or("Runtime archive contains an unsafe path.")?;
        validate_entry(&entry, &relative)?;
        let name = normalize_runtime_archive_path(&relative)?;
        if !entry.is_dir() && name.rsplit('/').next() == Some("runtime-manifest.json") {
            manifest_count += 1;
        }
        if directory_flags.insert(name, entry.is_dir()).is_some() {
            return Err(format!(
                "Runtime archive contains a duplicate or case-colliding path: {}.",
                relative.display()
            )
            .into());
        }
        expanded_total = expanded_total
            .checked_add(entry.size())
            .ok_or("Runtime archive expanded size overflowed.")?;
        if expanded_total > RUNTIME_EXPANDED_LIMIT {
            return Err("Runtime archive exceeds the 4 GiB expanded-size limit.".into());
        }
        paths.push(relative);
    }
    // A complete index handles both parent-first and child-first archives.
    // No per-entry scan of previous entries or temporary prefix strings.
    for name in directory_flags.keys() {
        for (end, _) in name.match_indices('/') {
            if directory_flags.get(&name[..end]) == Some(&false) {
                return Err("Runtime archive contains a file/directory path conflict.".into());
            }
        }
    }
    if manifest_count != 1 || directory_flags.get("runtime-manifest.json") != Some(&false) {
        return Err("Runtime archive must contain exactly one root runtime-manifest.json.".into());
    }
    Ok((paths, expanded_total))
}

fn validate_entry(entry: &ZipFile<'_, File>, path: &Path) -> Result<(), String> {
    let depth = path.components().count();
    if depth == 0 || depth > RUNTIME_DEPTH_LIMIT {
        return Err(format!(
            "Runtime archive entry {} exceeds depth {RUNTIME_DEPTH_LIMIT}.",
            path.display()
        ));
    }
    if entry
        .unix_mode()
        .is_some_and(|mode| mode & 0o170000 == 0o120000)
    {
        return Err("Runtime archive contains a symbolic-link entry.".into());
    }
    if entry.size() > RUNTIME_ENTRY_SIZE_LIMIT {
        return Err(format!(
            "Runtime archive entry {} exceeds the 2 GiB limit.",
            path.display()
        ));
    }
    if entry.size()
        > entry
            .compressed_size()
            .saturating_mul(RUNTIME_COMPRESSION_RATIO_LIMIT)
    {
        return Err(format!(
            "Runtime archive entry {} exceeds the 200:1 compression-ratio limit.",
            path.display()
        ));
    }
    Ok(())
}

fn ensure_runtime_directory(directory: &Path) -> Result<(), String> {
    ensure_no_reparse_components(directory)?;
    std::fs::create_dir_all(directory)
        .map_err(|error| format!("Failed to create runtime folder: {error}"))?;
    ensure_no_reparse_components(directory)
}

fn extract_file(
    entry: &mut ZipFile<'_, File>,
    path: &Path,
    buffer: &mut [u8],
    check_cancelled: &dyn Fn() -> Result<(), UpdateRunError>,
) -> Result<(), UpdateRunError> {
    let mut output = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(|error| format!("Failed to create runtime file: {error}"))?;
    let mut copied = 0u64;
    loop {
        check_cancelled()?;
        let read = entry
            .read(buffer)
            .map_err(|error| format!("Failed to read runtime archive entry: {error}"))?;
        if read == 0 {
            break;
        }
        copied = copied
            .checked_add(read as u64)
            .ok_or("Runtime extraction byte count overflowed.")?;
        if copied > entry.size() || copied > RUNTIME_ENTRY_SIZE_LIMIT {
            return Err("Runtime archive entry exceeded its declared size.".into());
        }
        check_cancelled()?;
        output
            .write_all(&buffer[..read])
            .map_err(|error| format!("Failed to extract runtime file: {error}"))?;
    }
    if copied != entry.size() {
        return Err("Runtime archive entry ended before its declared size.".into());
    }
    output
        .flush()
        .map_err(|error| format!("Failed to flush runtime file: {error}"))?;
    output
        .sync_all()
        .map_err(|error| format!("Failed to sync runtime file: {error}"))?;
    Ok(())
}

pub(super) fn normalize_runtime_archive_path(path: &Path) -> Result<String, String> {
    let mut components = Vec::new();
    for component in path.components() {
        let Component::Normal(name) = component else {
            return Err("Runtime archive contains a non-normal path component.".into());
        };
        let name = name
            .to_str()
            .ok_or_else(|| "Runtime archive paths must be UTF-8.".to_string())?;
        validate_runtime_path_component(name)?;
        components.push(name.to_ascii_lowercase());
    }
    if components.is_empty() {
        return Err("Runtime archive contains an empty path.".into());
    }
    Ok(components.join("/"))
}

pub(super) fn validate_runtime_path_component(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 128
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        || name.ends_with(['.', ' '])
        || is_windows_reserved_device_name(name)
    {
        return Err("Runtime archive contains a non-canonical Windows path.".into());
    }
    Ok(())
}

pub(super) fn is_windows_reserved_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    let upper = stem.to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || upper
            .strip_prefix("COM")
            .or_else(|| upper.strip_prefix("LPT"))
            .is_some_and(|suffix| {
                matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
            })
}
