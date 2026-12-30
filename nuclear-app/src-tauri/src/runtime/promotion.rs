use super::cache::{RuntimeCache, RuntimeCacheMutation};
use super::manifest::{
    installed_runtime_is_owned, parse_dotted_numeric_version, validate_manifest_at,
    validate_runtime_version, RuntimeCurrentPointer, RuntimeSignatureVerifier,
    RUNTIME_CURRENT_POINTER,
};
use super::verified::{
    build_verified_runtime_snapshot_at, VerifiedRuntimeSnapshot, VERIFIED_RUNTIME_CACHE,
};
use crate::file_checks::{ensure_no_reparse_components, metadata_if_present};
use crate::lifecycle::{PublicationKind, UpdateRunError, UpdateTaskContext};
use crate::runtime_transaction::{
    self, RuntimeMutationLock, RuntimeTransaction, RuntimeTransactionCheckpoint,
};
use std::fs;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

pub(super) fn authorize_runtime_replacement(
    final_dir: &Path,
    version: &str,
) -> Result<bool, String> {
    let had_existing = metadata_if_present(final_dir)?.is_some();
    if had_existing && !installed_runtime_is_owned(final_dir, version)? {
        return Err("Refusing to replace an unowned managed runtime directory.".into());
    }
    Ok(had_existing)
}

pub(super) struct RuntimePublicationRequest {
    pub(super) managed_root: PathBuf,
    pub(super) candidate_dir: PathBuf,
    pub(super) update_id: String,
    pub(super) runtime_version: String,
    pub(super) bundled_root: Option<PathBuf>,
    pub(super) signature_verifier: RuntimeSignatureVerifier,
}

pub(super) struct RuntimePublicationOutcome {
    pub(super) installed_version: String,
    pub(super) warnings: Vec<String>,
}

pub(super) async fn publish_verified_candidate(
    request: RuntimePublicationRequest,
    context: &UpdateTaskContext,
) -> Result<RuntimePublicationOutcome, UpdateRunError> {
    publish_verified_candidate_with_cache(request, context, &VERIFIED_RUNTIME_CACHE).await
}

pub(super) async fn publish_verified_candidate_with_cache(
    request: RuntimePublicationRequest,
    context: &UpdateTaskContext,
    runtime_cache: &RuntimeCache<VerifiedRuntimeSnapshot>,
) -> Result<RuntimePublicationOutcome, UpdateRunError> {
    context.check_cancelled()?;
    let commit = tokio::task::spawn_blocking(move || RuntimeCommit::prepare(request))
        .await
        .map_err(|error| format!("Runtime publication preparation failed: {error}"))??;
    let mutation = tokio::select! {
        biased;
        _ = context.cancelled() => return Err(UpdateRunError::Cancelled),
        mutation = runtime_cache.begin_mutation() => mutation,
    };
    // The cache has released its file handles. The worker must own both
    // guards until the final paths are verified, even if the waiter exits.
    let context = context.clone();
    tokio::task::spawn_blocking(move || commit.run(&context, mutation))
        .await
        .map_err(|error| format!("Runtime publication worker failed: {error}"))?
}

struct RuntimeCommit {
    request: RuntimePublicationRequest,
    transaction: RuntimeTransaction,
    _lock: RuntimeMutationLock,
}

impl RuntimeCommit {
    fn prepare(request: RuntimePublicationRequest) -> Result<Self, String> {
        let root = &request.managed_root;
        let lock = RuntimeMutationLock::acquire(root)?;
        // The download took place outside this lock. Never replace another
        // install's journal if it appeared since the last recovery pass.
        if !runtime_transaction::protected_update_ids(root)?.is_empty() {
            return Err(
                "A previous runtime update needs recovery. Restart the app and retry.".into(),
            );
        }
        let version = &request.runtime_version;
        let had_existing = authorize_runtime_replacement(&root.join(version), version)?;
        let transaction =
            RuntimeTransaction::new(request.update_id.clone(), version.clone(), had_existing)?;
        let paths = transaction.paths(root);
        if request.candidate_dir != paths.candidate {
            return Err("Runtime candidate does not match its durable transaction path.".into());
        }
        if metadata_if_present(&paths.backup)?.is_some() {
            return Err("Refusing to overwrite an unexpected runtime backup path.".into());
        }
        Ok(Self {
            request,
            transaction,
            _lock: lock,
        })
    }

    fn run(
        mut self,
        context: &UpdateTaskContext,
        mutation: RuntimeCacheMutation<VerifiedRuntimeSnapshot>,
    ) -> Result<RuntimePublicationOutcome, UpdateRunError> {
        let result = self.activate(context);
        // A successful rollback needs fresh verified handles just as much
        // as a new installation. Never reuse a handle across a directory move.
        let request = self.request;
        let verified = build_verified_runtime_snapshot_at(
            &request.managed_root,
            request.bundled_root.as_deref(),
            request.signature_verifier,
            &CancellationToken::new(),
        );
        let warning = verified.as_ref().err().map(|error| {
            format!("Runtime was published, but its verified runtime cache could not be refreshed: {error}")
        });
        mutation.publish(verified);
        let mut warnings = result?;
        warnings.extend(warning);
        Ok(RuntimePublicationOutcome {
            installed_version: request.runtime_version,
            warnings,
        })
    }

    fn activate(&mut self, context: &UpdateTaskContext) -> Result<Vec<String>, UpdateRunError> {
        let root = &self.request.managed_root;
        let publication = context.enter_publication(PublicationKind::RuntimeCommit)?;
        promote_runtime_atomically(root, &mut self.transaction)?;
        self.transaction
            .set_checkpoint(RuntimeTransactionCheckpoint::CurrentPointerCommitted);
        let checkpoint = runtime_transaction::store(root, &self.transaction);
        publication.commit();

        // From here the new tools are active. Failures are warnings and must
        // leave enough information for recovery to finish on the next start.
        let cleanup = checkpoint
            .map_err(|error| {
                format!(
                    "Runtime is active, but its pointer checkpoint could not be persisted: {error}"
                )
            })
            .and_then(|()| finish_publication(root, &mut self.transaction));
        Ok(cleanup.err().into_iter().collect())
    }
}

pub(super) fn promote_runtime_atomically(
    root: &Path,
    transaction: &mut RuntimeTransaction,
) -> Result<(), String> {
    let paths = transaction.paths(root);
    runtime_transaction::store(root, transaction)?;
    if transaction.had_existing {
        if let Err(error) = fs::rename(&paths.final_dir, &paths.backup) {
            let cause = format!("Failed to stage the existing runtime for replacement: {error}");
            return Err(rollback_error(root, cause, Ok(())));
        }
        transaction.set_checkpoint(RuntimeTransactionCheckpoint::OldMoved);
        if let Err(error) = runtime_transaction::store(root, transaction) {
            let cause = format!("Failed to persist the old-runtime checkpoint: {error}");
            let restore = fs::rename(&paths.backup, &paths.final_dir).map_err(|e| e.to_string());
            return Err(rollback_error(root, cause, restore));
        }
    }

    if let Err(error) = fs::rename(&paths.candidate, &paths.final_dir) {
        let restore = if transaction.had_existing {
            fs::rename(&paths.backup, &paths.final_dir).map_err(|e| e.to_string())
        } else {
            Ok(())
        };
        return Err(rollback_error(
            root,
            format!("Failed to publish runtime bundle: {error}"),
            restore,
        ));
    }
    transaction.set_checkpoint(RuntimeTransactionCheckpoint::NewPublished);
    let activation = runtime_transaction::store(root, transaction)
        .map_err(|error| format!("Failed to persist the new-runtime checkpoint: {error}"))
        .and_then(|()| write_current_pointer(root, &transaction.runtime_version));
    if let Err(error) = activation {
        let restore = rollback_runtime_promotion(
            &paths.candidate,
            &paths.final_dir,
            &paths.backup,
            transaction.had_existing,
        );
        return Err(rollback_error(root, error, restore));
    }
    Ok(())
}

fn rollback_error(root: &Path, cause: String, restore: Result<(), String>) -> String {
    if let Err(error) = restore {
        return format!("{cause} Runtime rollback also failed: {error}");
    }
    match runtime_transaction::clear(root) {
        Ok(()) => cause,
        Err(error) => format!("{cause} The transaction record could not be cleared: {error}"),
    }
}

pub(super) fn rollback_runtime_promotion(
    candidate_dir: &Path,
    final_dir: &Path,
    backup_dir: &Path,
    had_existing: bool,
) -> Result<(), String> {
    fs::rename(final_dir, candidate_dir)
        .map_err(|error| format!("Failed to withdraw the newly published runtime: {error}"))?;
    if had_existing {
        if let Err(error) = fs::rename(backup_dir, final_dir) {
            let restore_new_error = fs::rename(candidate_dir, final_dir).err();
            return Err(match restore_new_error {
                Some(restore_new_error) => format!(
                    "Failed to restore the previous runtime: {error}. Restoring the new runtime also failed: {restore_new_error}"
                ),
                None => format!("Failed to restore the previous runtime: {error}"),
            });
        }
    }
    Ok(())
}

fn finish_publication(root: &Path, transaction: &mut RuntimeTransaction) -> Result<(), String> {
    if transaction.had_existing {
        let backup = transaction.paths(root).backup;
        if !installed_runtime_is_owned(&backup, &transaction.runtime_version)? {
            return Err("Runtime is ready, but backup ownership changed. The backup was preserved for recovery.".into());
        }
        fs::remove_dir_all(&backup).map_err(|error| {
            format!(
                "Runtime is ready, but cleanup of backup {} failed: {error}",
                backup.display()
            )
        })?;
    }
    transaction.set_checkpoint(RuntimeTransactionCheckpoint::BackupCleaned);
    runtime_transaction::store(root, transaction).map_err(|error| {
        format!("Runtime is active, but its cleanup checkpoint could not be persisted: {error}")
    })?;
    runtime_transaction::clear(root).map_err(|error| {
        format!("Runtime is active, but its completed transaction record remains: {error}")
    })?;
    prune_runtime_versions(root, &transaction.runtime_version)
}

pub(super) fn write_current_pointer(root: &Path, runtime_version: &str) -> Result<(), String> {
    validate_runtime_version(runtime_version)?;
    ensure_no_reparse_components(root)?;
    let pointer = RuntimeCurrentPointer {
        schema_version: 1,
        runtime_version: runtime_version.to_string(),
    };
    let bytes = serde_json::to_vec(&pointer)
        .map_err(|error| format!("Failed to serialize runtime pointer: {error}"))?;
    crate::file_move::replace_metadata(
        &root.join(RUNTIME_CURRENT_POINTER),
        &bytes,
        "runtime pointer",
    )
}

// A user copy of an installation also contains the ownership marker. Only
// the exact sibling name generated by RuntimeTransaction::paths is a backup.
fn backup_version(name: &str) -> Option<&str> {
    let (version, id) = name.strip_prefix(".backup-")?.split_once('-')?;
    (uuid::Uuid::parse_str(id).ok()?.to_string() == id).then_some(version)
}

pub(super) fn prune_runtime_versions(root: &Path, current: &str) -> Result<(), String> {
    // A pointer or cleanup checkpoint can fail even after activation. Leave
    // every potential recovery source intact until the journal is resolved.
    if !runtime_transaction::protected_update_ids(root)?.is_empty() {
        return Ok(());
    }
    let entries = fs::read_dir(root)
        .map_err(|error| format!("Failed to inspect managed runtimes: {error}"))?;
    let mut versions = Vec::new();
    let mut remove = Vec::new();
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("Failed to enumerate managed runtimes: {error}"))?;
        let filename = entry.file_name();
        let Some(name) = filename.to_str() else {
            continue;
        };
        if name == current {
            continue;
        }
        let backup = backup_version(name);
        let version = backup.unwrap_or(name);
        let Some(key) = parse_dotted_numeric_version(version) else {
            continue;
        };
        let kind = entry
            .file_type()
            .map_err(|error| format!("Failed to inspect a managed runtime: {error}"))?;
        if !kind.is_dir() {
            continue;
        }
        let path = entry.path();
        if !installed_runtime_is_owned(&path, version)?
            || !validate_manifest_at(&path, false)
                .is_ok_and(|manifest| manifest.runtime_version == version)
        {
            continue;
        }
        let item = (path, version.to_owned());
        if backup.is_some() {
            remove.push(item);
        } else {
            versions.push((key, item));
        }
    }

    // Keep the current runtime and the newest other owned version.
    versions.sort_unstable_by(|left, right| right.0.cmp(&left.0));
    remove.extend(versions.into_iter().skip(1).map(|(_, item)| item));
    for (path, version) in remove {
        if !installed_runtime_is_owned(&path, &version)? {
            return Err(format!(
                "Refusing to remove runtime {} because ownership changed.",
                path.display()
            ));
        }
        fs::remove_dir_all(&path).map_err(|error| {
            format!(
                "Runtime is ready, but cleanup of {} failed: {error}",
                path.display()
            )
        })?;
    }
    Ok(())
}
