//! Resume interrupted installs under the mutation lock. Each move is
//! checkpointed and the published path is authenticated before activation.
use super::manifest::{installed_runtime_is_owned, validate_authenticated_runtime_at};
use super::promotion::write_current_pointer;
use super::workspace::runtime_update_work_root_is_owned;
use crate::file_checks::metadata_if_present;
use crate::runtime_transaction::{
    self, RuntimeMutationLock, RuntimeTransaction, RuntimeTransactionCheckpoint as Checkpoint,
    RuntimeTransactionPaths,
};
use std::fs;
use std::path::Path;

pub(super) fn authenticated_owned_runtime(path: &Path, version: &str) -> bool {
    validate_authenticated_runtime_at(
        path,
        version,
        crate::updater::verify_release_signature_for_key,
        true,
    )
    .is_ok()
}

pub(super) fn recover_runtime_update_transaction_at(
    root: &Path,
    validate: &dyn Fn(&Path, &str) -> bool,
) -> Result<(), String> {
    let _mutation_lock = RuntimeMutationLock::acquire(root)?;
    if !runtime_transaction::quarantined_update_ids(root)?.is_empty() {
        return Err("A quarantined runtime transaction requires manual recovery before updates can continue.".into());
    }
    let Some(transaction) = runtime_transaction::load(root)? else {
        return Ok(());
    };
    Recovery {
        root,
        paths: transaction.paths(root),
        transaction,
        validate,
    }
    .resume()
}

struct Recovery<'a> {
    root: &'a Path,
    paths: RuntimeTransactionPaths,
    transaction: RuntimeTransaction,
    validate: &'a dyn Fn(&Path, &str) -> bool,
}

impl Recovery<'_> {
    fn resume(mut self) -> Result<(), String> {
        let candidate = metadata_if_present(&self.paths.candidate)?.is_some();
        let published = metadata_if_present(&self.paths.final_dir)?.is_some();
        let backup = metadata_if_present(&self.paths.backup)?.is_some();
        let version = &self.transaction.runtime_version;
        let checkpoint = self.transaction.checkpoint;
        // A committed move consumes the candidate. A new directory there
        // must never cause a verified installation to be rolled back.
        if candidate
            && (matches!(
                checkpoint,
                Checkpoint::CurrentPointerCommitted | Checkpoint::BackupCleaned
            ) || (published && backup))
        {
            return self
                .quarantine("Unexpected staging data remains alongside a published runtime.");
        }
        if backup
            && (!self.transaction.had_existing
                || !installed_runtime_is_owned(&self.paths.backup, version)?)
        {
            return self.quarantine("Recovery retained an unexpected or unowned runtime backup.");
        }

        if candidate
            && runtime_update_work_root_is_owned(&self.paths.work_root)
            && (self.validate)(&self.paths.candidate, version)
        {
            self.publish_candidate(published, backup)?;
            return self.verify_and_finish();
        }
        if published && !candidate && (self.validate)(&self.paths.final_dir, version) {
            if checkpoint == Checkpoint::CandidateVerified
                && self.transaction.had_existing
                && !backup
            {
                return self.quarantine(
                    "The verified candidate and previous-runtime backup are both missing.",
                );
            }
            return self.finish();
        }
        if backup && (self.validate)(&self.paths.backup, version) {
            self.restore_backup(published)?;
            return self.verify_and_finish();
        }
        self.quarantine("No authenticated runtime transaction source is available.")
    }

    fn publish_candidate(&mut self, published: bool, backup: bool) -> Result<(), String> {
        if published {
            if !self.transaction.had_existing
                || !installed_runtime_is_owned(
                    &self.paths.final_dir,
                    &self.transaction.runtime_version,
                )?
            {
                return self.quarantine(
                    "An unexpected or unowned directory occupies the runtime destination.",
                );
            }
            if metadata_if_present(&self.paths.backup)?.is_some() {
                return self.quarantine("A runtime backup appeared during recovery.");
            }
            fs::rename(&self.paths.final_dir, &self.paths.backup).map_err(|error| {
                format!("Failed to stage the old runtime during recovery: {error}")
            })?;
            self.checkpoint(Checkpoint::OldMoved)?;
        } else if self.transaction.had_existing && !backup {
            return self.quarantine("The previous runtime is missing during transaction recovery.");
        }
        if metadata_if_present(&self.paths.final_dir)?.is_some() {
            return self
                .quarantine("The runtime destination reappeared during transaction recovery.");
        }
        fs::rename(&self.paths.candidate, &self.paths.final_dir).map_err(|error| {
            format!("Failed to publish the recovered runtime candidate: {error}")
        })?;
        self.checkpoint(Checkpoint::NewPublished)
    }

    fn restore_backup(&mut self, published: bool) -> Result<(), String> {
        let version = &self.transaction.runtime_version;
        if published {
            if !installed_runtime_is_owned(&self.paths.final_dir, version)? {
                return self.quarantine("Recovery cannot replace an unowned runtime destination.");
            }
            let quarantine = self.root.join(format!(
                ".runtime-quarantine-{version}-{}",
                self.transaction.update_id
            ));
            if metadata_if_present(&quarantine)?.is_some() {
                return self.quarantine("The runtime quarantine destination already exists.");
            }
            fs::rename(&self.paths.final_dir, &quarantine)
                .map_err(|error| format!("Failed to quarantine the invalid runtime: {error}"))?;
        }
        if metadata_if_present(&self.paths.final_dir)?.is_some() {
            return self
                .quarantine("The runtime destination reappeared before backup restoration.");
        }
        fs::rename(&self.paths.backup, &self.paths.final_dir).map_err(|error| {
            format!("Failed to restore the authenticated runtime backup: {error}")
        })?;
        self.checkpoint(Checkpoint::NewPublished)
    }

    fn verify_and_finish(self) -> Result<(), String> {
        if !(self.validate)(&self.paths.final_dir, &self.transaction.runtime_version) {
            return self.quarantine(
                "The recovered runtime failed integrity validation at its final path.",
            );
        }
        self.finish()
    }

    fn finish(mut self) -> Result<(), String> {
        write_current_pointer(self.root, &self.transaction.runtime_version)?;
        self.checkpoint(Checkpoint::CurrentPointerCommitted)?;
        if metadata_if_present(&self.paths.backup)?.is_some() {
            if !self.transaction.had_existing
                || !installed_runtime_is_owned(
                    &self.paths.backup,
                    &self.transaction.runtime_version,
                )?
            {
                return self.quarantine("Recovery retained an unowned runtime backup.");
            }
            fs::remove_dir_all(&self.paths.backup).map_err(|error| {
                format!("Failed to remove the recovered runtime backup: {error}")
            })?;
        }
        self.checkpoint(Checkpoint::BackupCleaned)?;
        runtime_transaction::clear(self.root)
    }

    fn checkpoint(&mut self, checkpoint: Checkpoint) -> Result<(), String> {
        self.transaction.set_checkpoint(checkpoint);
        runtime_transaction::store(self.root, &self.transaction)
    }

    fn quarantine(&self, reason: &str) -> Result<(), String> {
        runtime_transaction::quarantine(self.root, &self.transaction)?;
        Err(format!(
            "Runtime transaction was quarantined without deleting its artifacts: {reason}"
        ))
    }
}
