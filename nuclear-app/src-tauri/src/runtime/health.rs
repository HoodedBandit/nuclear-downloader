//! Probe one verified generation. Its cache reader pins all executables until
//! every probe completes, even if a replacement starts while we are checking.
use super::manifest::{
    app_plugin_dir, bundled_executable_root, managed_runtime_root, version_sort_key, ToolSpec,
    REQUIRED_TOOLS,
};
use super::verified::{
    debug_tool_path, initialize_runtime_cache_at, VerifiedRuntimeSnapshot, VERIFIED_RUNTIME_CACHE,
};
use crate::models::{DownloaderRuntimeState, DownloaderRuntimeStatus, DownloaderToolStatus};
use futures_util::future::join_all;
use std::path::Path;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub(super) const MIN_RECOMMENDED_YTDLP_VERSION: &str = "2026.08.19";
// First launch can require Windows Defender to inspect the large, freshly
// unpacked yt-dlp and FFmpeg executables. Keep the probes bounded, but allow
// enough time for that cold-start scan instead of reporting a false repair.
const TOOL_PROBE_TIMEOUT: Duration = Duration::from_secs(30);

const CHECK_CANCELLED: &str = "Runtime health check was cancelled during shutdown.";

pub(super) async fn check_downloader_runtime() -> DownloaderRuntimeStatus {
    check_downloader_runtime_cancellable(CancellationToken::new())
        .await
        .unwrap_or_else(|error| DownloaderRuntimeStatus {
            state: DownloaderRuntimeState::RepairRequired,
            runtime_version: None,
            source: "missing".into(),
            update_available: false,
            latest_runtime_version: None,
            runtime_dir: None,
            plugin_dir: app_plugin_dir().display().to_string(),
            message: Some(error),
            tools: Vec::new(),
        })
}

pub(crate) async fn check_downloader_runtime_cancellable(
    cancellation: CancellationToken,
) -> Result<DownloaderRuntimeStatus, String> {
    runtime_health(cancellation, false).await
}

// Startup reports versions bound to the verified file handles. A manual
// recheck always launches the tools, including when an initial check is in flight.
pub(crate) async fn runtime_health(
    cancellation: CancellationToken,
    startup: bool,
) -> Result<DownloaderRuntimeStatus, String> {
    if cancellation.is_cancelled() {
        return Err(CHECK_CANCELLED.into());
    }
    let pinned = initialize_runtime_cache_at(
        &VERIFIED_RUNTIME_CACHE,
        managed_runtime_root(),
        bundled_executable_root(),
        crate::updater::verify_release_signature_for_key,
        cancellation.clone(),
    )
    .await;
    let snapshot = pinned
        .as_ref()
        .map(|read| read.as_deref())
        .map_err(String::as_str);
    let tools = tokio::select! {
        biased;
        _ = cancellation.cancelled() => return Err(CHECK_CANCELLED.into()),
        statuses = join_all(REQUIRED_TOOLS.iter().map(|&spec| tool_status(spec, snapshot, startup))) => statuses,
    };

    let (state, message) = evaluate_tools(&tools, snapshot.is_err());
    let source = tools
        .iter()
        .find(|tool| tool.available)
        .map_or("missing", |tool| tool.source.as_str())
        .to_owned();
    let runtime = snapshot.ok().flatten();
    Ok(DownloaderRuntimeStatus {
        state,
        runtime_version: runtime.and_then(|s| s.runtime_version.clone()),
        source,
        update_available: false,
        latest_runtime_version: None,
        runtime_dir: runtime
            .and_then(|s| s.runtime_dir.as_ref())
            .map(|path| path.display().to_string()),
        plugin_dir: app_plugin_dir().display().to_string(),
        message: Some(message),
        tools,
    })
}

pub(super) fn evaluate_tools(
    tools: &[DownloaderToolStatus],
    validation_failed: bool,
) -> (DownloaderRuntimeState, String) {
    use DownloaderRuntimeState::{Ready, ReadyWithWarnings, RepairRequired};
    if validation_failed {
        return (
            RepairRequired,
            "The managed runtime pointer or installed files failed integrity validation. Repair the downloader runtime.".into(),
        );
    }
    let missing: Vec<_> = tools
        .iter()
        .filter(|tool| tool.required && !tool.available)
        .map(|tool| tool.name.as_str())
        .collect();
    if !missing.is_empty() {
        return (
            RepairRequired,
            format!(
                "Downloader runtime is missing or cannot run required tools: {}.",
                missing.join(", ")
            ),
        );
    }
    if tools
        .iter()
        .any(|tool| tool.name == "deno" && !tool.available)
    {
        return (
            ReadyWithWarnings,
            "YouTube JavaScript runtime is missing; some public videos may fail.".into(),
        );
    }
    if tools
        .iter()
        .find(|tool| tool.name == "yt-dlp")
        .and_then(|tool| tool.version.as_deref())
        .is_some_and(|version| is_ytdlp_stale(version, MIN_RECOMMENDED_YTDLP_VERSION))
    {
        return (
            ReadyWithWarnings,
            format!(
                "yt-dlp is older than the recommended baseline {MIN_RECOMMENDED_YTDLP_VERSION}."
            ),
        );
    }
    (Ready, "Downloader runtime is ready.".into())
}

async fn tool_status(
    spec: ToolSpec,
    snapshot: Result<Option<&VerifiedRuntimeSnapshot>, &str>,
    startup: bool,
) -> DownloaderToolStatus {
    let mut status = DownloaderToolStatus {
        name: spec.name.to_owned(),
        required: spec.required,
        available: false,
        version: None,
        path: None,
        source: "missing".into(),
        error: None,
    };
    let resolved = match snapshot {
        Ok(Some(snapshot)) => snapshot.tools.get(spec.name).map(|tool| {
            (
                tool.path.as_path(),
                snapshot.source.as_str(),
                Some(&tool.version),
            )
        }),
        Ok(None) => debug_tool_path(spec.name).map(|path| (path, "path", None)),
        Err(error) => {
            status.source = "managed".into();
            status.error = Some(error.to_owned());
            return status;
        }
    };
    let Some((path, source, version)) = resolved else {
        status.error = Some(if spec.required {
            "Required runtime tool was not found.".into()
        } else {
            "Optional runtime tool was not found.".into()
        });
        return status;
    };
    status.source = source.to_owned();
    status.path = Some(path.display().to_string());
    if let Some(version) = version.filter(|_| startup) {
        status.available = true;
        status.version = Some(version.clone());
        return status;
    }
    match tool_version(spec.name, path).await {
        Ok(version) => {
            status.available = true;
            status.version = Some(version);
        }
        Err(error) => status.error = Some(error),
    }
    status
}

async fn tool_version(name: &str, path: &Path) -> Result<String, String> {
    let output = crate::downloader::process::run_supervised_probe(
        path,
        tool_version_args(name),
        TOOL_PROBE_TIMEOUT,
        64 * 1024,
        64 * 1024,
    )
    .await?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(if stderr.trim().is_empty() {
            format!(
                "{name} exited with code {}",
                output.status.code().unwrap_or(-1)
            )
        } else {
            stderr.trim().to_string()
        });
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let first_line = stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("unknown");

    Ok(first_line.to_string())
}

pub(super) fn tool_version_args(name: &str) -> &'static [&'static str] {
    match name {
        "ffmpeg" | "ffprobe" => &["-version"],
        _ => &["--version"],
    }
}

pub(super) fn is_ytdlp_stale(version: &str, minimum: &str) -> bool {
    version_sort_key(version) < version_sort_key(minimum)
}
