//! Private update staging. Only a UUID directory with an exact marker and
//! no matching active or quarantined transaction is eligible for cleanup.
use super::manifest::{read_regular_bounded_file, write_new_record, RUNTIME_UPDATE_OWNER_MARKER};
use crate::file_checks::{ensure_no_reparse_components, metadata_if_present};
use crate::runtime_transaction::{self, RuntimeMutationLock};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

const MARKER: &[u8] = b"schemaVersion=1\n";

pub(super) struct UpdateWorkspace {
    pub(super) managed_root: PathBuf,
    pub(super) path: PathBuf,
    pub(super) id: String,
}

impl UpdateWorkspace {
    pub(super) fn create(managed_root: PathBuf, id: Uuid) -> Result<Self, String> {
        let _lock = RuntimeMutationLock::acquire(&managed_root)?;
        let updates = managed_root.join(".updates");
        ensure_no_reparse_components(&updates)?;
        fs::create_dir_all(&updates)
            .map_err(|error| format!("Failed to create runtime staging root: {error}"))?;
        ensure_no_reparse_components(&updates)?;
        let id = id.to_string();
        let path = updates.join(&id);
        fs::create_dir(&path)
            .map_err(|error| format!("Failed to create a fresh runtime workspace: {error}"))?;
        if let Err(error) = write_new_record(&path, RUNTIME_UPDATE_OWNER_MARKER, MARKER) {
            // Only roll back an empty directory that this call created.
            let _ = fs::remove_dir(&path);
            return Err(error);
        }
        Ok(Self {
            managed_root,
            path,
            id,
        })
    }

    pub(super) fn finish(self) -> Result<(), String> {
        let _lock = RuntimeMutationLock::acquire(&self.managed_root)?;
        let protected = runtime_transaction::protected_update_ids(&self.managed_root)?;
        if !is_protected(&protected, &self.id) {
            remove_owned_runtime_update_dir(&self.path)?;
        }
        Ok(())
    }
}

fn is_protected(protected: &HashSet<String>, name: &str) -> bool {
    // NTFS preserves the spelling it enumerates. The journal can use a
    // different case for the very same directory.
    protected.iter().any(|id| id.eq_ignore_ascii_case(name))
}

pub(super) fn runtime_update_work_root_is_owned(path: &Path) -> bool {
    let marker = path.join(RUNTIME_UPDATE_OWNER_MARKER);
    read_regular_bounded_file(&marker, MARKER.len() as u64, "runtime update marker")
        .is_ok_and(|bytes| bytes == MARKER)
}

pub(super) fn cleanup_abandoned_runtime_updates_at(
    updates: &Path,
    protected: &HashSet<String>,
) -> Result<(), String> {
    ensure_no_reparse_components(updates)?;
    if metadata_if_present(updates)?.is_none() {
        return Ok(());
    }
    let entries = fs::read_dir(updates)
        .map_err(|error| format!("Failed to inspect runtime update staging: {error}"))?;
    for entry in entries {
        let entry = entry
            .map_err(|error| format!("Failed to enumerate runtime update staging: {error}"))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if Uuid::parse_str(name).is_err() || is_protected(protected, name) {
            continue;
        }
        let path = entry.path();
        if runtime_update_work_root_is_owned(&path) {
            remove_owned_runtime_update_dir(&path)?;
        }
    }
    Ok(())
}

pub(super) fn remove_owned_runtime_update_dir(path: &Path) -> Result<(), String> {
    if metadata_if_present(path)?.is_none() {
        return Ok(());
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("Runtime update staging has an invalid name.")?;
    if Uuid::parse_str(name).is_err() || !runtime_update_work_root_is_owned(path) {
        return Err(
            "Refusing to remove runtime staging without its exact ownership marker.".into(),
        );
    }
    ensure_no_reparse_components(path)?;
    fs::remove_dir_all(path)
        .map_err(|error| format!("Cleanup of owned runtime staging failed: {error}"))
}
