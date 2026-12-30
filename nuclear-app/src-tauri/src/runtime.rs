mod archive;
mod cache;
mod health;
mod manifest;
mod promotion;
mod recovery;
mod release;
mod verified;
mod workspace;

#[cfg(test)]
use archive::normalize_runtime_archive_path;
use archive::{download_archive, extract_runtime_zip};
use health::check_downloader_runtime;
pub(crate) use health::{check_downloader_runtime_cancellable, runtime_health};
#[cfg(test)]
use health::{is_ytdlp_stale, tool_version_args, MIN_RECOMMENDED_YTDLP_VERSION};
pub(crate) use manifest::validate_runtime_version;
use manifest::{
    app_plugin_dir, bundled_executable_root, managed_runtime_root, read_release_manifest,
    version_sort_key, write_runtime_auth_contract, write_runtime_install_marker,
    RuntimeSignatureVerifier, REQUIRED_TOOLS,
};
use promotion::{publish_verified_candidate, RuntimePublicationOutcome, RuntimePublicationRequest};
use recovery::{authenticated_owned_runtime, recover_runtime_update_transaction_at};
use release::{build_client, fetch_latest_runtime_asset, RuntimeAssetSelection};
use workspace::{cleanup_abandoned_runtime_updates_at, UpdateWorkspace};

#[cfg(test)]
use manifest::{
    discover_managed_runtime_at, discover_managed_runtime_at_with_verifier,
    installed_runtime_is_owned, tool_exe_name, validate_manifest_at,
    validate_relative_manifest_path, RuntimeCurrentPointer, RuntimeManifest,
    RUNTIME_AUTH_DESCRIPTOR, RUNTIME_AUTH_SIGNATURE, RUNTIME_CURRENT_POINTER,
    RUNTIME_UPDATE_OWNER_MARKER,
};
#[cfg(test)]
use promotion::{
    authorize_runtime_replacement, promote_runtime_atomically,
    publish_verified_candidate_with_cache, rollback_runtime_promotion,
};
#[cfg(test)]
use release::{
    parse_runtime_descriptor, select_runtime_archive, select_runtime_descriptor_assets,
    SignedRuntimeDescriptor,
};

#[cfg(test)]
use crate::file_checks::ensure_no_reparse_components;
use crate::lifecycle::{UpdateRunError, UpdateTaskContext};
use crate::models::{
    DownloaderRuntimeState, DownloaderRuntimeStatus, DownloaderRuntimeUpdateCheck,
    DownloaderRuntimeUpdateProgress,
};
use crate::notifications::RuntimeProgressSink;
use crate::runtime_transaction::{self, RuntimeMutationLock};
#[cfg(test)]
use crate::runtime_transaction::{RuntimeTransaction, RuntimeTransactionCheckpoint};
#[cfg(test)]
use crate::updater::network::{GitHubRelease, GitHubReleaseAsset};
use reqwest::Client;
#[cfg(test)]
use std::collections::HashMap;
#[cfg(test)]
use std::fs::File;
#[cfg(test)]
use std::io::Write;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::LazyLock;
#[cfg(test)]
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(test)]
use std::sync::Mutex;

#[cfg(test)]
use cache::RuntimeCache;
#[cfg(test)]
use verified::{
    build_verified_bundled_snapshot_from_lock_at, build_verified_runtime_snapshot_async,
    initialize_test_runtime_cache_at, open_verified_tool_file, resolve_tool_lease_from_cache,
    resolve_tool_lease_uncached_at, validate_bundled_sidecar_lock, BundledSidecarLock,
    VerifiedRuntimeSnapshot, VerifiedRuntimeTool, BUNDLED_SIDECAR_LOCK,
};
use verified::{initialize_runtime_cache_at, VERIFIED_RUNTIME_CACHE};
pub(crate) use verified::{resolve_tool_lease, RuntimeToolLease};

#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct RuntimeHashCounters {
    total_invocations: u64,
    total_bytes: u64,
    manifest_invocations: u64,
    manifest_bytes: u64,
    tool_invocations: u64,
    tool_bytes: u64,
    resolution_calls: u64,
    successful_resolutions: u64,
}

#[cfg(test)]
static TEST_MANIFEST_HASH_INVOCATIONS: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static TEST_MANIFEST_HASH_BYTES: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static TEST_TOOL_HASH_INVOCATIONS: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static TEST_TOOL_HASH_BYTES: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static TEST_RUNTIME_RESOLUTION_CALLS: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static TEST_RUNTIME_SUCCESSFUL_RESOLUTIONS: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static TEST_SCOPED_HASH_COUNTERS: LazyLock<Mutex<HashMap<PathBuf, RuntimeHashCounters>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(test)]
fn reset_runtime_hash_counters() {
    for counter in [
        &TEST_MANIFEST_HASH_INVOCATIONS,
        &TEST_MANIFEST_HASH_BYTES,
        &TEST_TOOL_HASH_INVOCATIONS,
        &TEST_TOOL_HASH_BYTES,
        &TEST_RUNTIME_RESOLUTION_CALLS,
        &TEST_RUNTIME_SUCCESSFUL_RESOLUTIONS,
    ] {
        counter.store(0, Ordering::SeqCst);
    }
}

#[cfg(test)]
fn runtime_hash_counters() -> RuntimeHashCounters {
    let manifest_invocations = TEST_MANIFEST_HASH_INVOCATIONS.load(Ordering::SeqCst);
    let manifest_bytes = TEST_MANIFEST_HASH_BYTES.load(Ordering::SeqCst);
    let tool_invocations = TEST_TOOL_HASH_INVOCATIONS.load(Ordering::SeqCst);
    let tool_bytes = TEST_TOOL_HASH_BYTES.load(Ordering::SeqCst);
    RuntimeHashCounters {
        total_invocations: manifest_invocations + tool_invocations,
        total_bytes: manifest_bytes + tool_bytes,
        manifest_invocations,
        manifest_bytes,
        tool_invocations,
        tool_bytes,
        resolution_calls: TEST_RUNTIME_RESOLUTION_CALLS.load(Ordering::SeqCst),
        successful_resolutions: TEST_RUNTIME_SUCCESSFUL_RESOLUTIONS.load(Ordering::SeqCst),
    }
}

#[cfg(test)]
fn reset_runtime_hash_counters_for_root(root: &Path) {
    TEST_SCOPED_HASH_COUNTERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(root.to_path_buf(), RuntimeHashCounters::default());
}

#[cfg(test)]
fn runtime_hash_counters_for_root(root: &Path) -> RuntimeHashCounters {
    TEST_SCOPED_HASH_COUNTERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(root)
        .copied()
        .unwrap_or_default()
}

#[cfg(test)]
fn record_scoped_hash_invocation(path: &Path, is_runtime_tool: bool) {
    let mut scopes = TEST_SCOPED_HASH_COUNTERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for (root, counters) in scopes.iter_mut() {
        if path.starts_with(root) {
            counters.total_invocations += 1;
            if is_runtime_tool {
                counters.tool_invocations += 1;
            } else {
                counters.manifest_invocations += 1;
            }
        }
    }
}

#[cfg(test)]
fn record_scoped_hash_bytes(path: &Path, is_runtime_tool: bool, bytes: u64) {
    let mut scopes = TEST_SCOPED_HASH_COUNTERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for (root, counters) in scopes.iter_mut() {
        if path.starts_with(root) {
            counters.total_bytes += bytes;
            if is_runtime_tool {
                counters.tool_bytes += bytes;
            } else {
                counters.manifest_bytes += bytes;
            }
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct YtdlpCommandConfig {
    pub ffmpeg_dir: Option<PathBuf>,
    pub deno_path: Option<PathBuf>,
    pub plugin_dir: Option<PathBuf>,
    pub cache_dir: Option<PathBuf>,
}

impl YtdlpCommandConfig {
    pub(crate) fn new(ffmpeg: &Path, deno_path: Option<PathBuf>) -> Self {
        let plugins = app_plugin_dir();
        Self {
            ffmpeg_dir: ffmpeg.parent().map(Path::to_path_buf),
            deno_path,
            plugin_dir: plugins.is_dir().then_some(plugins),
            // Keep the preview's persistent extractor data out of the
            // user's shared yt-dlp cache. Normal builds keep their defaults.
            cache_dir: cfg!(feature = "local-preview")
                .then(|| manifest::local_data_root().join("yt-dlp-cache")),
        }
    }
}

pub fn diagnostic_summary() -> String {
    REQUIRED_TOOLS
        .iter()
        .map(|tool| {
            resolve_tool_lease(tool.name)
                .ok()
                .flatten()
                .map(|resolution| resolution.diagnostic_summary(tool.name))
                .unwrap_or_else(|| format!("{}=missing", tool.name))
        })
        .collect::<Vec<_>>()
        .join("; ")
}

pub(crate) async fn initialize_runtime_cache(
    cancellation: CancellationToken,
) -> Result<(), String> {
    initialize_runtime_cache_at(
        &VERIFIED_RUNTIME_CACHE,
        managed_runtime_root(),
        bundled_executable_root(),
        crate::updater::verify_release_signature_for_key,
        cancellation,
    )
    .await
    .map(drop)
}

pub(crate) async fn check_downloader_runtime_update_with_status_cancellable(
    cancellation: CancellationToken,
    take_health: impl FnOnce() -> Option<DownloaderRuntimeStatus>,
) -> Result<(DownloaderRuntimeUpdateCheck, DownloaderRuntimeStatus), String> {
    let client = build_client()?;
    let latest = tokio::select! {
        biased;
        _ = cancellation.cancelled() => {
            return Err("Runtime update check was cancelled during shutdown.".into());
        }
        result = fetch_latest_runtime_asset(&client) => result,
    }?;

    if cancellation.is_cancelled() {
        return Err("Runtime update check was cancelled during shutdown.".into());
    }
    let local_status = match take_health() {
        Some(status) => status,
        None => check_downloader_runtime_cancellable(cancellation).await?,
    };
    let update = release::compare_local_runtime(&local_status, &latest.version);
    Ok((update, local_status))
}

pub async fn update_downloader_runtime(
    progress: RuntimeProgressSink,
    context: UpdateTaskContext,
) -> Result<DownloaderRuntimeStatus, UpdateRunError> {
    let result = update_downloader_runtime_inner(&progress, &context).await;
    if let Err(error) = &result {
        let (status, message) = match error {
            UpdateRunError::Cancelled => ("cancelled", "Runtime update was cancelled.".to_string()),
            UpdateRunError::Failed(error) => ("error", error.summary.clone()),
        };
        emit_runtime_progress(&progress, status, None, 0, None, Some(message));
    }
    result
}

async fn update_downloader_runtime_inner(
    progress: &RuntimeProgressSink,
    context: &UpdateTaskContext,
) -> Result<DownloaderRuntimeStatus, UpdateRunError> {
    emit_runtime_progress(
        progress,
        "checking",
        None,
        0,
        None,
        Some("Checking GitHub Releases for a downloader runtime bundle.".into()),
    );

    let client = build_client()?;
    let selection = tokio::select! {
        biased;
        _ = context.cancelled() => return Err(UpdateRunError::Cancelled),
        result = fetch_latest_runtime_asset(&client) => result,
    }?;
    context.check_cancelled()?;
    recover_runtime_update_transaction().await?;
    context.check_cancelled()?;
    cleanup_abandoned_runtime_updates().await?;
    context.check_cancelled()?;
    let workspace = tokio::task::spawn_blocking(|| {
        UpdateWorkspace::create(managed_runtime_root(), uuid::Uuid::new_v4())
    })
    .await
    .map_err(|error| format!("Runtime staging worker failed: {error}"))??;
    let archive_size = selection.archive_size;
    let result = install_runtime(&workspace, &client, selection, progress, context).await;
    let cleanup = tokio::task::spawn_blocking(move || workspace.finish())
        .await
        .unwrap_or_else(|error| Err(format!("Runtime cleanup worker failed: {error}")));
    let RuntimePublicationOutcome {
        installed_version,
        mut warnings,
    } = match result {
        Ok(outcome) => outcome,
        Err(error) => {
            if let Err(cleanup) = cleanup {
                eprintln!("Runtime update stopped and staging cleanup failed: {cleanup}");
            }
            return Err(error);
        }
    };
    if let Err(cleanup) = cleanup {
        warnings.push(cleanup);
    }

    emit_runtime_progress(
        progress,
        "complete",
        Some(installed_version),
        archive_size,
        Some(archive_size),
        Some("Downloader runtime is updated.".into()),
    );

    let mut status = check_downloader_runtime().await;
    if !warnings.is_empty() {
        if status.state == DownloaderRuntimeState::Ready {
            status.state = DownloaderRuntimeState::ReadyWithWarnings;
        }
        let cleanup_message = warnings.join(" ");
        status.message = Some(match status.message.take() {
            Some(message) => format!("{message} {cleanup_message}"),
            None => cleanup_message,
        });
    }
    Ok(status)
}

async fn install_runtime(
    workspace: &UpdateWorkspace,
    client: &Client,
    selection: RuntimeAssetSelection,
    progress: &RuntimeProgressSink,
    context: &UpdateTaskContext,
) -> Result<RuntimePublicationOutcome, UpdateRunError> {
    context.check_cancelled()?;
    if Path::new(&selection.archive_name).file_name() != Some(selection.archive_name.as_ref()) {
        return Err("Runtime release returned an unsafe archive filename.".into());
    }
    let archive_path = workspace.path.join(&selection.archive_name);
    emit_runtime_progress(
        progress,
        "downloading",
        Some(selection.version.clone()),
        0,
        Some(selection.archive_size),
        Some(format!("Downloading {}.", selection.archive_name)),
    );
    download_archive(progress, client, &selection, &archive_path, context).await?;
    context.check_cancelled()?;
    emit_runtime_progress(
        progress,
        "installing",
        Some(selection.version.clone()),
        selection.archive_size,
        Some(selection.archive_size),
        Some("Verifying and installing runtime bundle.".into()),
    );
    let worker = context.clone();
    let staging_dir = workspace.path.join("extracted");
    let (candidate_dir, runtime_version) = tokio::task::spawn_blocking(move || {
        let dir = extract_runtime_zip(&archive_path, &staging_dir, &|| worker.check_cancelled())?;
        prepare_extracted_runtime(
            &dir,
            &selection,
            &worker,
            crate::updater::verify_release_signature_for_key,
        )?;
        Ok::<_, UpdateRunError>((dir, selection.version))
    })
    .await
    .map_err(|error| format!("Runtime preparation worker failed: {error}"))??;
    context.check_cancelled()?;
    publish_verified_candidate(
        RuntimePublicationRequest {
            managed_root: workspace.managed_root.clone(),
            candidate_dir,
            update_id: workspace.id.clone(),
            runtime_version,
            bundled_root: bundled_executable_root(),
            signature_verifier: crate::updater::verify_release_signature_for_key,
        },
        context,
    )
    .await
}

// Runs on the extraction worker. Join all hash workers before returning,
// even if cancellation races a failing read. Only a fully verified candidate
// gets the ownership record required for publication and later recovery.
fn prepare_extracted_runtime(
    dir: &Path,
    selection: &RuntimeAssetSelection,
    context: &UpdateTaskContext,
    signature_verifier: RuntimeSignatureVerifier,
) -> Result<(), UpdateRunError> {
    context.check_cancelled()?;
    let manifest = read_release_manifest(dir, &selection.version, &selection.manifest_sha256)?;
    let tools =
        verified::verify_manifest_tools(dir, &manifest, &context.child_cancellation_token());
    context.check_cancelled()?;
    let _leases = tools?;
    write_runtime_auth_contract(
        dir,
        &selection.descriptor_bytes,
        &selection.signature_bytes,
        signature_verifier,
    )?;
    context.check_cancelled()?;
    write_runtime_install_marker(dir, &manifest.runtime_version)?;
    context.check_cancelled()
}

pub async fn cleanup_abandoned_runtime_updates() -> Result<(), String> {
    let managed_root = managed_runtime_root();
    tokio::task::spawn_blocking(move || {
        let _mutation_lock = RuntimeMutationLock::acquire(&managed_root)?;
        let protected = runtime_transaction::protected_update_ids(&managed_root)?;
        cleanup_abandoned_runtime_updates_at(&managed_root.join(".updates"), &protected)
    })
    .await
    .map_err(|error| format!("Runtime staging cleanup worker failed: {error}"))?
}

pub async fn recover_runtime_update_transaction() -> Result<(), String> {
    let managed_root = managed_runtime_root();
    tokio::task::spawn_blocking(move || {
        recover_runtime_update_transaction_at(&managed_root, &authenticated_owned_runtime)
    })
    .await
    .map_err(|error| format!("Runtime recovery worker failed: {error}"))?
}

fn emit_runtime_progress(
    progress: &RuntimeProgressSink,
    status: &str,
    version: Option<String>,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
    message: Option<String>,
) {
    progress(DownloaderRuntimeUpdateProgress {
        status: status.to_string(),
        version,
        downloaded_bytes,
        total_bytes,
        message,
    });
}

#[cfg(test)]
pub(crate) mod test_support;

#[cfg(test)]
mod tests;
