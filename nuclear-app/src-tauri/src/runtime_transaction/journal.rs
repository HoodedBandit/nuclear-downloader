use super::filesystem::ensure_regular_path;
use super::RuntimeTransaction;
use crate::bounded_read::{read_bounded, BoundedReadError};
use crate::file_checks::{is_reparse_metadata, metadata_if_present, open_for_verification};
use std::collections::HashSet;
use std::fs::File;
use std::path::Path;

pub(super) const JOURNAL_FILE: &str = ".runtime-transaction-v1.json";
pub(super) const JOURNAL_LIMIT: u64 = 64 * 1024;
pub(super) const QUARANTINE_PREFIX: &str = ".runtime-transaction-v1.quarantine-";

pub(crate) fn load(root: &Path) -> Result<Option<RuntimeTransaction>, String> {
    let path = root.join(JOURNAL_FILE);
    if metadata_if_present(&path)?.is_none() {
        return Ok(None);
    }
    read_journal(&path).map(Some)
}

fn read_journal(path: &Path) -> Result<RuntimeTransaction, String> {
    ensure_regular_path(path, false, "runtime transaction journal")?;
    let mut file = open_for_verification(path)
        .map_err(|error| format!("Failed to open runtime transaction journal: {error}"))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("Failed to inspect runtime transaction journal: {error}"))?;
    if !metadata.is_file() || is_reparse_metadata(&metadata) {
        return Err("Runtime transaction journal is not a regular file.".into());
    }
    if metadata.len() > JOURNAL_LIMIT {
        return Err("Runtime transaction journal exceeds the 64 KiB limit.".into());
    }
    read_opened_journal(&mut file)
}

pub(super) fn read_opened_journal(file: &mut File) -> Result<RuntimeTransaction, String> {
    let bytes = read_bounded(file, JOURNAL_LIMIT).map_err(|error| match error {
        BoundedReadError::Io(error) => {
            format!("Failed to read runtime transaction journal: {error}")
        }
        _ => "Runtime transaction journal exceeds the 64 KiB limit.".to_owned(),
    })?;
    let transaction = serde_json::from_slice::<RuntimeTransaction>(&bytes)
        .map_err(|error| format!("Failed to parse runtime transaction journal: {error}"))?;
    transaction.validate()?;
    Ok(transaction)
}

pub(crate) fn store(root: &Path, transaction: &RuntimeTransaction) -> Result<(), String> {
    transaction.validate()?;
    ensure_regular_path(root, true, "managed runtime root")?;
    let bytes = serde_json::to_vec(transaction)
        .map_err(|error| format!("Failed to serialize runtime transaction journal: {error}"))?;
    let persisted = serde_json::from_slice::<RuntimeTransaction>(&bytes)
        .map_err(|error| format!("Failed to validate runtime transaction journal: {error}"))?;
    if &persisted != transaction {
        return Err("Runtime transaction journal did not round-trip exactly.".into());
    }
    crate::file_move::replace_metadata(
        &root.join(JOURNAL_FILE),
        &bytes,
        "runtime transaction journal",
    )
}

pub(crate) fn clear(root: &Path) -> Result<(), String> {
    let path = root.join(JOURNAL_FILE);
    if metadata_if_present(&path)?.is_none() {
        return Ok(());
    }
    ensure_regular_path(&path, false, "runtime transaction journal")?;
    std::fs::remove_file(path)
        .map_err(|error| format!("Failed to clear runtime transaction journal: {error}"))
}

pub(crate) fn quarantine(root: &Path, transaction: &RuntimeTransaction) -> Result<(), String> {
    transaction.validate()?;
    let source = root.join(JOURNAL_FILE);
    ensure_regular_path(&source, false, "runtime transaction journal")?;
    let current = load(root)?
        .ok_or_else(|| "Runtime transaction journal disappeared before quarantine.".to_string())?;
    if &current != transaction {
        return Err(
            "Runtime transaction journal changed before quarantine; all artifacts were retained."
                .into(),
        );
    }
    let destination = root.join(format!("{QUARANTINE_PREFIX}{}.json", transaction.update_id));
    if metadata_if_present(&destination)?.is_some() {
        return Err("A runtime transaction quarantine record already exists.".into());
    }
    crate::file_move::publish(&source, &destination)
        .map_err(|error| format!("Failed to quarantine runtime transaction journal: {error}"))
}

pub(crate) fn protected_update_ids(root: &Path) -> Result<HashSet<String>, String> {
    let mut protected = quarantined_update_ids(root)?;
    if let Some(transaction) = load(root)? {
        protected.insert(transaction.update_id);
    }
    Ok(protected)
}

pub(crate) fn quarantined_update_ids(root: &Path) -> Result<HashSet<String>, String> {
    let mut protected = HashSet::new();
    let entries = std::fs::read_dir(root)
        .map_err(|error| format!("Failed to inspect runtime transaction records: {error}"))?;
    for entry in entries {
        let entry = entry
            .map_err(|error| format!("Failed to enumerate runtime transaction records: {error}"))?;
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with(QUARANTINE_PREFIX) || !name.ends_with(".json") {
            continue;
        }
        let transaction = read_journal(&entry.path())?;
        let name_update_id = name
            .strip_prefix(QUARANTINE_PREFIX)
            .and_then(|value| value.strip_suffix(".json"))
            .ok_or_else(|| "Quarantined runtime transaction name is invalid.".to_string())?;
        if name_update_id != transaction.update_id {
            return Err(
                "Quarantined runtime transaction name does not match its update ID.".into(),
            );
        }
        protected.insert(transaction.update_id);
    }
    Ok(protected)
}
