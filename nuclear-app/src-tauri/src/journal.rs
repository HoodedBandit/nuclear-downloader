use crate::app_error::AppError;
use crate::file_move::PendingReplacement;
use crate::models::{
    OperationKind, OperationSnapshot, OperationState, PendingAppUpdateRecovery, QueueItemRecord,
    QueueItemState, SharedRecord, APP_SCHEMA_VERSION,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::ops::Deref;
use std::path::PathBuf;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(test)]
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
#[cfg(test)]
pub(crate) use tests::TestJournalSavePause;

mod encoding;
mod platform;
mod validation;

use platform::{
    acquire_journal_lock, journal_too_large, protect_for_current_user, read_encrypted_journal,
    unprotect_for_current_user,
};
use validation::{validate_journal_structure, validate_serialized_schema, LatestReferencePolicy};

pub(crate) const TERMINAL_RETENTION_MS: u64 = 7 * 24 * 60 * 60 * 1_000;
pub(crate) const MAX_TERMINAL_ATTEMPTS: usize = 200;
pub(crate) const MAX_DECRYPTED_JOURNAL_BYTES: usize = 32 * 1024 * 1024;
const MAX_ENCRYPTED_JOURNAL_BYTES: u64 = 40 * 1024 * 1024;
const JOURNAL_FILENAME: &str = "state-v1.dpapi";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistentJournal {
    pub schema_version: u32,
    #[serde(default)]
    pub revision: u64,
    pub queue: Vec<SharedRecord<QueueItemRecord>>,
    pub operations: Vec<SharedRecord<OperationSnapshot>>,
    #[serde(default)]
    pub pending_app_update: Option<PendingAppUpdateRecovery>,
}

impl Default for PersistentJournal {
    fn default() -> Self {
        Self {
            schema_version: APP_SCHEMA_VERSION,
            revision: 0,
            queue: Vec::new(),
            operations: Vec::new(),
            pending_app_update: None,
        }
    }
}

impl PersistentJournal {
    pub fn normalize_after_restart(&mut self, now_ms: u64) -> bool {
        let mut changed = false;
        let pending_app_update_id = self
            .pending_app_update
            .as_ref()
            .map(|pending| pending.operation_id.as_str());
        let mut interrupted_preparations = HashSet::new();
        for operation in &mut self.operations {
            if operation.inspection_result.take().is_some() {
                changed = true;
            }
            if !operation.state.is_terminal()
                && Some(operation.id.as_str()) != pending_app_update_id
            {
                operation.state = OperationState::Interrupted;
                operation.phase = None;
                operation.finished_at_ms = Some(now_ms);
                operation.updated_at_ms = now_ms;
                operation.error = Some(
                    AppError::new(
                        "interrupted",
                        "The application stopped before this operation finished.",
                    )
                    .retryable(true),
                );
                changed = true;
            }
            if operation.kind == OperationKind::Inspection
                && operation.state == OperationState::Interrupted
            {
                interrupted_preparations.insert(operation.id.as_str());
            }
        }
        for item in &mut self.queue {
            // An earlier interrupted attempt can still be in history after a
            // successful retry, a cancellation, or a later preparation failure.
            let interrupted = item.preparation == Some(crate::models::QueuePreparation::Pending)
                && item
                    .preparation_operation_id
                    .as_deref()
                    .is_some_and(|id| interrupted_preparations.contains(id));
            if matches!(item.state, QueueItemState::Queued | QueueItemState::Running)
                || (interrupted && item.state != QueueItemState::Interrupted)
            {
                item.state = QueueItemState::Interrupted;
                item.updated_at_ms = now_ms;
                changed = true;
            }
        }
        let retention = self.prune_and_repair_latest_references(now_ms);
        changed || retention.changed()
    }

    pub(crate) fn prune_and_repair_latest_references(
        &mut self,
        now_ms: u64,
    ) -> JournalRetentionChanges {
        let outputs_backfilled = self.backfill_completed_outputs();
        let pending_app_update_id = self
            .pending_app_update
            .as_ref()
            .map(|pending| pending.operation_id.as_str());
        let removed = operation_ids_to_prune(
            self.operations.iter().map(Deref::deref),
            self.queue.iter().map(Deref::deref),
            pending_app_update_id,
            now_ms,
        );
        let mut removed_operation_ids = Vec::with_capacity(removed.len());
        if !removed.is_empty() {
            self.operations.retain(|operation| {
                if removed.contains(&operation.id) {
                    removed_operation_ids.push(operation.id.clone());
                    false
                } else {
                    true
                }
            });
        }
        self.operations.sort_by(|left, right| {
            left.created_at_ms
                .cmp(&right.created_at_ms)
                .then_with(|| left.id.cmp(&right.id))
        });

        let mut cleared_latest_operation_item_ids = Vec::new();
        if self
            .queue
            .iter()
            .any(|item| item.latest_operation_id.is_some())
        {
            let retained: HashSet<_> = self.operations.iter().map(|op| op.id.as_str()).collect();
            for item in &mut self.queue {
                if item
                    .latest_operation_id
                    .as_deref()
                    .is_some_and(|id| !retained.contains(id))
                {
                    item.latest_operation_id = None;
                    cleared_latest_operation_item_ids.push(item.id.clone());
                }
            }
        }

        JournalRetentionChanges {
            outputs_backfilled,
            removed_operation_ids,
            cleared_latest_operation_item_ids,
        }
    }

    fn backfill_completed_outputs(&mut self) -> bool {
        // Only legacy completed rows need this lookup. Index once, before
        // retention can evict an older attempt which still proves its output.
        let mut missing = self
            .queue
            .iter_mut()
            .filter(|item| {
                item.state == QueueItemState::Completed
                    && item.published_output.is_none()
                    && item.latest_operation_id.is_some()
            })
            .peekable();
        if missing.peek().is_none() {
            return false;
        }
        let downloads: HashMap<_, _> = self
            .operations
            .iter()
            .filter(|op| {
                op.kind == OperationKind::Download && op.state == OperationState::Completed
            })
            .map(|op| (op.id.as_str(), op))
            .collect();
        let mut changed = false;
        for item in missing {
            let output = item
                .latest_operation_id
                .as_deref()
                .and_then(|id| downloads.get(id))
                .filter(|op| op.queue_item_id.as_deref() == Some(item.id.as_str()))
                .and_then(|op| op.published_output.as_ref());
            if let Some(output) = output {
                item.published_output = Some(output.clone());
                changed = true;
            }
        }
        changed
    }

    fn prepare_for_persistence(mut self, now_ms: u64) -> Result<Self, AppError> {
        // CookieConfig contains only the selected mode/browser or cookies.txt
        // path. Cookie database/file contents are never read into this journal.
        // Inspection payloads are transient capability records. Persisting them
        // would multiply untrusted remote metadata across operation history.
        for operation in &mut self.operations {
            if operation.inspection_result.is_some() {
                operation.inspection_result = None;
            }
        }
        self.prune_and_repair_latest_references(now_ms);
        validate_journal_structure(&self, LatestReferencePolicy::RequirePresent)?;
        Ok(self)
    }
}

/// Compute removals identically for live state and the journal. Work in
/// progress and the pending installer handoff never consume a history slot.
pub(crate) fn operation_ids_to_prune<'a>(
    operations: impl IntoIterator<Item = &'a OperationSnapshot>,
    queue: impl IntoIterator<Item = &'a QueueItemRecord>,
    pending_app_update_id: Option<&str>,
    now_ms: u64,
) -> HashSet<String> {
    let cutoff = now_ms.saturating_sub(TERMINAL_RETENTION_MS);
    let mut expired = Vec::new();
    let mut recent = Vec::new();
    for op in operations {
        if !op.state.is_terminal() || Some(op.id.as_str()) == pending_app_update_id {
            continue;
        }
        if op.finished_at_ms.unwrap_or(op.updated_at_ms) < cutoff {
            expired.push(op);
        } else {
            recent.push(op);
        }
    }
    if recent.len() > MAX_TERMINAL_ATTEMPTS {
        // The most recent attempts stay. Resolve timestamp ties by ID so
        // hash-map iteration order cannot change what survives a restart.
        recent.select_nth_unstable_by(MAX_TERMINAL_ATTEMPTS, |left, right| {
            right
                .finished_at_ms
                .unwrap_or(right.updated_at_ms)
                .cmp(&left.finished_at_ms.unwrap_or(left.updated_at_ms))
                .then_with(|| right.updated_at_ms.cmp(&left.updated_at_ms))
                .then_with(|| left.id.cmp(&right.id))
        });
        expired.extend_from_slice(&recent[MAX_TERMINAL_ATTEMPTS..]);
    }
    if expired.is_empty() {
        return HashSet::new();
    }

    // Durable rows store preparation links separately. Live rows keep the
    // same link in latest_operation_id until preparation is complete.
    let needs_receipts = expired.iter().any(|op| op.playlist_admission.is_some());
    let mut queued = HashSet::new();
    let mut preparing = HashSet::new();
    for item in queue {
        if needs_receipts {
            queued.insert(item.id.as_str());
        }
        if item.preparation == Some(crate::models::QueuePreparation::Pending) {
            if let Some(id) = item
                .preparation_operation_id
                .as_deref()
                .or(item.latest_operation_id.as_deref())
            {
                preparing.insert(id);
            }
        }
    }
    expired
        .into_iter()
        .filter(|op| !preparing.contains(op.id.as_str()))
        .filter(|op| {
            !op.playlist_admission.as_ref().is_some_and(|receipt| {
                receipt
                    .item_ids
                    .iter()
                    .any(|id| queued.contains(id.as_str()))
            })
        })
        .map(|op| op.id.clone())
        .collect()
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct JournalRetentionChanges {
    outputs_backfilled: bool,
    pub(crate) removed_operation_ids: Vec<String>,
    pub(crate) cleared_latest_operation_item_ids: Vec<String>,
}

impl JournalRetentionChanges {
    fn changed(&self) -> bool {
        self.outputs_backfilled
            || !self.removed_operation_ids.is_empty()
            || !self.cleared_latest_operation_item_ids.is_empty()
    }
}

#[derive(Debug)]
pub struct JournalStore {
    path: PathBuf,
    _lock: fs::File,
    persisted_revision: Mutex<u64>,
    #[cfg(test)]
    fail_saves_remaining: AtomicUsize,
    #[cfg(test)]
    save_attempts: AtomicUsize,
    #[cfg(test)]
    save_pause: Mutex<Option<Arc<TestJournalSavePause>>>,
}

impl JournalStore {
    pub fn default_path() -> Result<PathBuf, AppError> {
        let root = dirs::data_local_dir()
            .ok_or_else(|| AppError::internal("Could not locate per-user application data."))?
            .join(crate::app_paths::USER_DATA_FOLDER);
        Ok(root.join(JOURNAL_FILENAME))
    }

    pub fn open_default() -> Result<(Self, PersistentJournal, Option<PathBuf>), AppError> {
        Self::open(Self::default_path()?)
    }

    pub fn open(path: PathBuf) -> Result<(Self, PersistentJournal, Option<PathBuf>), AppError> {
        let journal_lock = acquire_journal_lock(&path)?;
        let store = Self {
            path,
            _lock: journal_lock,
            persisted_revision: Mutex::new(0),
            #[cfg(test)]
            fail_saves_remaining: AtomicUsize::new(0),
            #[cfg(test)]
            save_attempts: AtomicUsize::new(0),
            #[cfg(test)]
            save_pause: Mutex::new(None),
        };
        let Some(metadata) =
            crate::file_checks::regular_file_metadata(&store.path).map_err(|error| {
                AppError::internal("Could not inspect the application journal.")
                    .with_detail(error.kind().to_string())
            })?
        else {
            return Ok((store, PersistentJournal::default(), None));
        };
        // Report known oversize even when another process still has the
        // file open for writing. Recheck the size on the pinned handle.
        if metadata.len() > MAX_ENCRYPTED_JOURNAL_BYTES {
            return Err(journal_too_large());
        }

        match store.read() {
            Ok(mut journal) => {
                let persisted_revision = journal.revision;
                let normalized = journal.normalize_after_restart(now_ms());
                *store
                    .persisted_revision
                    .lock()
                    .map_err(|_| AppError::internal("The journal writer lock is unavailable."))? =
                    persisted_revision;
                if normalized {
                    journal.revision = persisted_revision.saturating_add(1);
                    store.save(&journal)?;
                }
                Ok((store, journal, None))
            }
            Err(error) if error.code == "journal_corrupt" => {
                let quarantine = store.quarantine_corrupt()?;
                Ok((store, PersistentJournal::default(), Some(quarantine)))
            }
            Err(error) => Err(error),
        }
    }

    pub fn save(&self, journal: &PersistentJournal) -> Result<(), AppError> {
        self.save_owned(journal.clone(), now_ms())
    }

    pub(crate) fn save_owned(
        &self,
        journal: PersistentJournal,
        retention_now: u64,
    ) -> Result<(), AppError> {
        // Both save paths feed this single validation boundary. The prepared
        // value stays immutable and never leaves this call before encryption.
        let journal = journal.prepare_for_persistence(retention_now)?;
        let mut persisted_revision = self
            .persisted_revision
            .lock()
            .map_err(|_| AppError::internal("The journal writer lock is unavailable."))?;
        if journal.revision <= *persisted_revision {
            return Ok(());
        }
        #[cfg(test)]
        self.save_attempts.fetch_add(1, Ordering::SeqCst);
        #[cfg(test)]
        if self
            .fail_saves_remaining
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                remaining.checked_sub(1)
            })
            .is_ok()
        {
            return Err(AppError::internal(
                "Injected application journal publication failure.",
            ));
        }
        let parent = self
            .path
            .parent()
            .ok_or_else(|| AppError::internal("Journal path did not have a parent folder."))?;
        fs::create_dir_all(parent).map_err(|error| {
            AppError::internal("Could not create the application data folder.")
                .with_detail(error.kind().to_string())
        })?;

        let protected = protect_for_current_user(&encoding::serialize_journal(&journal)?)?;
        let pending =
            PendingReplacement::write(&self.path, protected.as_ref()).map_err(|error| {
                AppError::internal("Could not persist the application journal.")
                    .with_detail(error.kind().to_string())
            })?;
        drop(protected);
        #[cfg(test)]
        self.pause_save_for_test();
        pending.commit().map_err(|error| {
            AppError::internal("Could not publish the application journal.")
                .with_detail(error.kind().to_string())
        })?;
        *persisted_revision = journal.revision;
        Ok(())
    }

    fn read(&self) -> Result<PersistentJournal, AppError> {
        let mut input = crate::file_checks::open_for_verification(&self.path)
            .map_err(|_| AppError::internal("Could not read the application journal."))?;
        let metadata = input
            .metadata()
            .map_err(|_| AppError::internal("Could not inspect the application journal."))?;
        if !metadata.is_file() || crate::file_checks::is_reparse_metadata(&metadata) {
            return Err(AppError::internal(
                "The application journal is not a regular file.",
            ));
        }
        if metadata.len() > MAX_ENCRYPTED_JOURNAL_BYTES {
            return Err(journal_too_large());
        }
        let plaintext = unprotect_for_current_user(&read_encrypted_journal(&mut input)?)?;
        let journal = encoding::deserialize_journal(plaintext.as_ref())?;
        drop(plaintext);
        validate_journal_structure(&journal, LatestReferencePolicy::AllowDangling)?;
        Ok(journal)
    }

    fn quarantine_corrupt(&self) -> Result<PathBuf, AppError> {
        let quarantine = self.path.with_extension(format!("corrupt-{}", now_ms()));
        crate::file_move::publish(&self.path, &quarantine).map_err(|error| {
            AppError::internal("Could not quarantine the corrupt application journal.")
                .with_detail(error.kind().to_string())
        })?;
        Ok(quarantine)
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests;
