use super::archive::validate_runtime_path_component;
use super::release::parse_runtime_descriptor;
use super::verified::verify_manifest_tools;
#[cfg(test)]
use super::{
    record_scoped_hash_bytes, record_scoped_hash_invocation, TEST_MANIFEST_HASH_BYTES,
    TEST_MANIFEST_HASH_INVOCATIONS,
};
use crate::bounded_read::{read_bounded, BoundedReadError};
use crate::file_checks::{
    ensure_no_reparse_components, is_reparse_metadata, metadata_if_present, open_for_verification,
};
use crate::updater::network::{SIGNATURE_LIMIT, SIGNED_METADATA_LIMIT};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::Ordering;
use tokio_util::sync::CancellationToken;

pub(super) const RUNTIME_MANIFEST_LIMIT: u64 = 64 * 1024;
pub(super) const RUNTIME_ENTRY_SIZE_LIMIT: u64 = 2 * 1024 * 1024 * 1024;
pub(super) const RUNTIME_CURRENT_POINTER: &str = "current.json";
pub(super) const RUNTIME_UPDATE_OWNER_MARKER: &str = ".nuclear-runtime-update-v1";
pub(super) const RUNTIME_INSTALL_OWNER_MARKER: &str = ".nuclear-runtime-install-v1";
pub(super) const RUNTIME_AUTH_DESCRIPTOR: &str = ".nuclear-runtime-descriptor-v1.json";
pub(super) const RUNTIME_AUTH_SIGNATURE: &str = ".nuclear-runtime-descriptor-v1.json.sig";

pub(super) type RuntimeSignatureVerifier = fn(&str, &[u8], &[u8]) -> Result<(), String>;

#[derive(Clone, Copy)]
pub(super) struct ToolSpec {
    pub(super) name: &'static str,
    pub(super) required: bool,
}

pub(super) const REQUIRED_TOOLS: &[ToolSpec] = &[
    ToolSpec {
        name: "yt-dlp",
        required: true,
    },
    ToolSpec {
        name: "ffmpeg",
        required: true,
    },
    ToolSpec {
        name: "ffprobe",
        required: true,
    },
    ToolSpec {
        name: "deno",
        required: false,
    },
];

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RuntimeManifest {
    #[serde(default)]
    pub(super) schema_version: u32,
    pub(super) runtime_version: String,
    pub(super) platform: String,
    pub(super) tools: Vec<RuntimeManifestTool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RuntimeManifestTool {
    pub(super) name: String,
    pub(super) version: String,
    pub(super) path: String,
    pub(super) sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RuntimeCurrentPointer {
    pub(super) schema_version: u32,
    pub(super) runtime_version: String,
}

pub(crate) fn validate_runtime_version(version: &str) -> Result<(), String> {
    if parse_dotted_numeric_version(version).is_none() {
        Err("Runtime version must contain exactly three numeric dotted components.".into())
    } else {
        Ok(())
    }
}

#[cfg(test)]
pub(super) fn discover_managed_runtime_at(
    root: &Path,
    verify_hashes: bool,
) -> Result<Option<(PathBuf, RuntimeManifest)>, String> {
    discover_managed_runtime_at_with_verifier(
        root,
        verify_hashes,
        crate::updater::verify_release_signature_for_key,
    )
}

pub(super) fn discover_managed_runtime_at_with_verifier(
    root: &Path,
    verify_hashes: bool,
    signature_verifier: RuntimeSignatureVerifier,
) -> Result<Option<(PathBuf, RuntimeManifest)>, String> {
    let Some(metadata) = metadata_if_present(root)? else {
        return Ok(None);
    };
    ensure_no_reparse_components(root)?;
    if !metadata.is_dir() || is_reparse_metadata(&metadata) {
        return Err("Managed runtime root must be a non-reparse directory.".into());
    }
    let pointer_path = root.join(RUNTIME_CURRENT_POINTER);
    if metadata_if_present(&pointer_path)?.is_none() {
        return discover_legacy_runtime(root, verify_hashes);
    }

    let bytes = read_regular_bounded_file(
        &pointer_path,
        RUNTIME_MANIFEST_LIMIT,
        "managed runtime pointer",
    )?;
    let pointer: RuntimeCurrentPointer = serde_json::from_slice(&bytes)
        .map_err(|error| format!("Failed to parse managed runtime pointer: {error}"))?;
    if pointer.schema_version != 1 || validate_runtime_version(&pointer.runtime_version).is_err() {
        return Err("Managed runtime pointer has an unsupported schema or version.".into());
    }
    let dir = root.join(&pointer.runtime_version);
    ensure_no_reparse_components(&dir)?;
    let manifest = if has_install_records(&dir)? {
        validate_authenticated_runtime_at(
            &dir,
            &pointer.runtime_version,
            signature_verifier,
            verify_hashes,
        )?
    } else {
        validate_manifest_at(&dir, verify_hashes)?
    };
    if manifest.runtime_version != pointer.runtime_version {
        return Err("Managed runtime pointer and manifest versions do not match.".into());
    }
    Ok(Some((dir, manifest)))
}

// Pre-0.6 installs have none of these files. A malformed marker or a
// partially missing auth contract is a repair condition, never legacy data.
fn has_install_records(dir: &Path) -> Result<bool, String> {
    for name in [
        RUNTIME_INSTALL_OWNER_MARKER,
        RUNTIME_AUTH_DESCRIPTOR,
        RUNTIME_AUTH_SIGNATURE,
    ] {
        if metadata_if_present(&dir.join(name))?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn discover_legacy_runtime(
    root: &Path,
    verify_hashes: bool,
) -> Result<Option<(PathBuf, RuntimeManifest)>, String> {
    // Validate every candidate but keep only the highest numeric version.
    let mut best: Option<(Version, PathBuf, RuntimeManifest)> = None;
    let entries = std::fs::read_dir(root)
        .map_err(|error| format!("Failed to inspect managed runtime root: {error}"))?;
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("Failed to enumerate managed runtime root: {error}"))?;
        let file_name = entry.file_name();
        let name = file_name
            .to_str()
            .ok_or("Managed runtime contains a non-UTF-8 entry name.")?;
        let Some(version) = parse_dotted_numeric_version(name) else {
            continue;
        };
        let path = entry.path();
        let metadata = std::fs::symlink_metadata(&path)
            .map_err(|error| format!("Failed to inspect managed runtime entry: {error}"))?;
        if !metadata.is_dir() || is_reparse_metadata(&metadata) {
            return Err("Managed runtime version entry must be a non-reparse directory.".into());
        }
        if has_install_records(&path)? {
            return Err(
                "Managed runtime current.json is missing for a marker-owned runtime.".into(),
            );
        }
        let manifest = validate_manifest_at(&path, verify_hashes)?;
        if manifest.runtime_version != name {
            return Err(
                "Legacy managed runtime directory and manifest versions do not match.".into(),
            );
        }
        if best
            .as_ref()
            .is_none_or(|(current, _, _)| version >= *current)
        {
            best = Some((version, path, manifest));
        }
    }
    Ok(best.map(|(_, path, manifest)| (path, manifest)))
}

pub(super) fn bundled_executable_root() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    std::env::current_exe()
        .ok()?
        .parent()
        .map(Path::to_path_buf)
}

pub(super) fn tool_exe_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

pub(super) fn validate_manifest_at(
    dir: &Path,
    verify_hashes: bool,
) -> Result<RuntimeManifest, String> {
    let manifest = read_manifest(dir, None)?;
    if verify_hashes {
        verify_manifest_tools(dir, &manifest, &CancellationToken::new())?;
    }
    Ok(manifest)
}

pub(super) fn read_release_manifest(
    dir: &Path,
    version: &str,
    manifest_sha256: &str,
) -> Result<RuntimeManifest, String> {
    let manifest = read_manifest(dir, Some(manifest_sha256))?;
    if manifest.runtime_version != version {
        return Err("Runtime descriptor and manifest versions do not match.".into());
    }
    Ok(manifest)
}

fn read_manifest(dir: &Path, expected_sha256: Option<&str>) -> Result<RuntimeManifest, String> {
    ensure_no_reparse_components(dir)?;
    let root_metadata = std::fs::symlink_metadata(dir)
        .map_err(|error| format!("Failed to inspect runtime root: {error}"))?;
    if !root_metadata.is_dir() || is_reparse_metadata(&root_metadata) {
        return Err("Runtime root must be a regular non-reparse directory.".into());
    }
    let canonical_root = std::fs::canonicalize(dir)
        .map_err(|error| format!("Failed to canonicalize runtime root: {error}"))?;
    let path = dir.join("runtime-manifest.json");
    let manifest_bytes =
        read_regular_bounded_file(&path, RUNTIME_MANIFEST_LIMIT, "runtime manifest")?;
    // Authenticate the very bytes we parse. Never reopen a path to check
    // a potentially different file, or hash tools from an invalid manifest.
    if let Some(expected) = expected_sha256 {
        #[cfg(test)]
        {
            TEST_MANIFEST_HASH_INVOCATIONS.fetch_add(1, Ordering::SeqCst);
            TEST_MANIFEST_HASH_BYTES.fetch_add(manifest_bytes.len() as u64, Ordering::SeqCst);
            record_scoped_hash_invocation(&path, false);
            record_scoped_hash_bytes(&path, false, manifest_bytes.len() as u64);
        }
        if format!("{:x}", Sha256::digest(&manifest_bytes)) != expected {
            return Err("Runtime manifest failed signed integrity validation.".into());
        }
    }
    let manifest = serde_json::from_slice::<RuntimeManifest>(&manifest_bytes)
        .map_err(|error| format!("Failed to parse runtime manifest: {error}"))?;

    if manifest.schema_version != 1 {
        return Err(format!(
            "Unsupported runtime manifest schema version {}.",
            manifest.schema_version
        ));
    }
    validate_runtime_version(&manifest.runtime_version)?;

    if manifest.platform != runtime_platform() {
        return Err(format!(
            "Runtime bundle platform {} does not match {}.",
            manifest.platform,
            runtime_platform()
        ));
    }

    for required in REQUIRED_TOOLS.iter().filter(|tool| tool.required) {
        if !manifest.tools.iter().any(|tool| tool.name == required.name) {
            return Err(format!("Runtime manifest is missing {}.", required.name));
        }
    }

    let mut seen_names = std::collections::HashSet::new();
    for tool in &manifest.tools {
        if !REQUIRED_TOOLS.iter().any(|spec| spec.name == tool.name)
            || !seen_names.insert(tool.name.as_str())
        {
            return Err("Runtime manifest contains an unknown or duplicate tool.".into());
        }
        if tool.version.trim().is_empty()
            || tool.version.len() > 256
            || tool.version.chars().any(char::is_control)
        {
            return Err(format!("Runtime tool {} is missing a version.", tool.name));
        }
        validate_relative_manifest_path(&tool.path)?;
        validate_canonical_sha256(&tool.sha256)?;
        let path = dir.join(&tool.path);
        ensure_no_reparse_components(&path)?;
        let metadata = std::fs::symlink_metadata(&path)
            .map_err(|error| format!("Failed to inspect runtime tool {}: {error}", tool.name))?;
        if !metadata.is_file()
            || is_reparse_metadata(&metadata)
            || metadata.len() == 0
            || metadata.len() > RUNTIME_ENTRY_SIZE_LIMIT
        {
            return Err(format!(
                "Runtime tool {} must be a nonempty bounded regular file.",
                tool.name
            ));
        }
        let canonical_tool = std::fs::canonicalize(&path).map_err(|error| {
            format!("Failed to canonicalize runtime tool {}: {error}", tool.name)
        })?;
        let relative = canonical_tool.strip_prefix(&canonical_root).map_err(|_| {
            format!(
                "Runtime tool {} resolves outside the runtime root.",
                tool.name
            )
        })?;
        if relative.as_os_str().is_empty() {
            return Err(format!(
                "Runtime tool {} does not resolve to a file beneath the runtime root.",
                tool.name
            ));
        }
    }
    Ok(manifest)
}

pub(super) fn validate_authenticated_runtime_at(
    dir: &Path,
    version: &str,
    signature_verifier: RuntimeSignatureVerifier,
    verify_hashes: bool,
) -> Result<RuntimeManifest, String> {
    if !installed_runtime_is_owned(dir, version)? {
        return Err("The managed runtime ownership marker is missing or invalid. Repair the downloader runtime.".into());
    }
    let descriptor_path = dir.join(RUNTIME_AUTH_DESCRIPTOR);
    let signature_path = dir.join(RUNTIME_AUTH_SIGNATURE);
    let descriptor_bytes = read_regular_bounded_file(
        &descriptor_path,
        SIGNED_METADATA_LIMIT,
        "installed runtime descriptor",
    )?;
    let signature_bytes = read_regular_bounded_file(
        &signature_path,
        SIGNATURE_LIMIT,
        "installed runtime descriptor signature",
    )?;
    let descriptor = parse_runtime_descriptor(&descriptor_bytes)?;
    signature_verifier(&descriptor.key_id, &descriptor_bytes, &signature_bytes)?;
    if descriptor.runtime_version != version {
        return Err("Installed runtime descriptor and directory versions do not match.".into());
    }
    let manifest = read_release_manifest(dir, version, &descriptor.manifest_sha256)?;
    if verify_hashes {
        verify_manifest_tools(dir, &manifest, &CancellationToken::new())?;
    }
    Ok(manifest)
}

pub(super) fn read_regular_bounded_file(
    path: &Path,
    limit: u64,
    label: &str,
) -> Result<Vec<u8>, String> {
    ensure_no_reparse_components(path)?;
    let invalid_file = || {
        let size = if limit.is_multiple_of(1024) && limit != 0 {
            format!("{} KiB", limit / 1024)
        } else {
            format!("{limit} bytes")
        };
        format!("The {label} must be a regular non-reparse file no larger than {size}.")
    };
    let initial = std::fs::symlink_metadata(path)
        .map_err(|error| format!("Failed to inspect {label}: {error}"))?;
    if !initial.is_file() || is_reparse_metadata(&initial) || initial.len() > limit {
        return Err(invalid_file());
    }
    let mut file =
        open_for_verification(path).map_err(|error| format!("Failed to read {label}: {error}"))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("Failed to inspect {label}: {error}"))?;
    if !metadata.is_file() || is_reparse_metadata(&metadata) || metadata.len() != initial.len() {
        return Err(invalid_file());
    }
    match read_bounded(&mut file, limit) {
        Ok(bytes) => Ok(bytes),
        Err(BoundedReadError::LimitExceeded | BoundedReadError::InvalidLimit) => {
            Err(invalid_file())
        }
        Err(BoundedReadError::Io(error)) => Err(format!("Failed to read {label}: {error}")),
    }
}

pub(super) fn validate_relative_manifest_path(path: &str) -> Result<(), String> {
    let path = Path::new(path);
    if path.as_os_str().is_empty() || path.as_os_str().len() > 512 || path.is_absolute() {
        return Err("Runtime manifest contains an unsafe tool path.".into());
    }
    for component in path.components() {
        let Component::Normal(name) = component else {
            return Err("Runtime manifest contains an unsafe tool path.".into());
        };
        let Some(name) = name.to_str() else {
            return Err("Runtime manifest tool paths must be UTF-8.".into());
        };
        validate_runtime_path_component(name)?;
    }
    Ok(())
}

pub(super) fn local_data_root() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(crate::app_paths::TOOL_DATA_FOLDER)
}

pub(super) fn managed_runtime_root() -> PathBuf {
    local_data_root().join("runtime")
}

pub(super) fn app_plugin_dir() -> PathBuf {
    local_data_root().join("plugins")
}

pub(super) fn runtime_platform() -> &'static str {
    if cfg!(all(windows, target_arch = "x86_64")) {
        "windows-x64"
    } else if cfg!(windows) {
        "windows"
    } else {
        "unknown"
    }
}

pub(super) fn version_sort_key(raw: &str) -> Version {
    let normalized = raw.trim().trim_start_matches('v');
    if let Some(version) = parse_dotted_numeric_version(normalized) {
        return version;
    }

    Version::parse(normalized).unwrap_or_else(|_| Version::new(0, 0, 0))
}

pub(super) fn parse_dotted_numeric_version(raw: &str) -> Option<Version> {
    let mut parts = raw.split('.');
    let mut values = [0; 3];
    for value in &mut values {
        let part = parts.next()?;
        if !part.as_bytes().first()?.is_ascii_digit() {
            return None;
        }
        *value = part.parse().ok()?;
    }
    let [major, minor, patch] = values;
    parts
        .next()
        .is_none()
        .then_some(Version::new(major, minor, patch))
}

pub(super) fn validate_canonical_sha256(value: &str) -> Result<(), String> {
    if !crate::artifact_contract::is_canonical_sha256(value) {
        return Err("Runtime SHA-256 must be 64 lowercase hexadecimal digits.".into());
    }
    Ok(())
}

pub(super) fn write_runtime_install_marker(dir: &Path, version: &str) -> Result<(), String> {
    validate_runtime_version(version)?;
    let contents = format!("schemaVersion=1\nruntimeVersion={version}\n");
    write_new_record(dir, RUNTIME_INSTALL_OWNER_MARKER, contents.as_bytes())
}

pub(super) fn write_new_record(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), String> {
    ensure_no_reparse_components(dir)?;
    let path = dir.join(name);
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .map_err(|error| format!("Failed to create {name}: {error}"))?;
    if let Err(error) = file.write_all(bytes).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(format!("Failed to persist {name}: {error}"));
    }
    Ok(())
}

pub(super) fn write_runtime_auth_contract(
    dir: &Path,
    descriptor_bytes: &[u8],
    signature_bytes: &[u8],
    signature_verifier: RuntimeSignatureVerifier,
) -> Result<(), String> {
    if descriptor_bytes.is_empty()
        || descriptor_bytes.len() as u64 > SIGNED_METADATA_LIMIT
        || signature_bytes.is_empty()
        || signature_bytes.len() as u64 > SIGNATURE_LIMIT
    {
        return Err("Runtime authentication contract exceeds its size limits.".into());
    }
    let descriptor = parse_runtime_descriptor(descriptor_bytes)?;
    signature_verifier(&descriptor.key_id, descriptor_bytes, signature_bytes)?;
    write_new_record(dir, RUNTIME_AUTH_DESCRIPTOR, descriptor_bytes)?;
    write_new_record(dir, RUNTIME_AUTH_SIGNATURE, signature_bytes)
}

pub(super) fn installed_runtime_is_owned(dir: &Path, version: &str) -> Result<bool, String> {
    if validate_runtime_version(version).is_err() || ensure_no_reparse_components(dir).is_err() {
        return Ok(false);
    }
    let marker = dir.join(RUNTIME_INSTALL_OWNER_MARKER);
    if metadata_if_present(&marker)?.is_none() {
        return Ok(false);
    }
    let expected = format!("schemaVersion=1\nruntimeVersion={version}\n");
    let contents =
        read_regular_bounded_file(&marker, expected.len() as u64, "runtime ownership marker");
    Ok(contents.is_ok_and(|bytes| bytes == expected.as_bytes()))
}
