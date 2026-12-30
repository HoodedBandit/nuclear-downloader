use super::command_args::{append_twitter_syndication_args, append_ytdlp_runtime_args};
use super::errors::{error_for_fetch, should_retry_with_twitter_syndication};
use super::process::{wait_with_bounded_output, DownloadJob, ProcessSpawnError, MAX_STDERR_BYTES};
use super::validation::validate_fetch_request;
use crate::app_error::AppError;
use crate::models::{CookieConfig, MediaSelection, UrlInspection};
use std::time::Duration;
use tokio::process::Command;

mod metadata;
mod records;

const MAX_INSPECTION_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const INSPECTION_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_PLAYLIST_ENTRIES: usize = 1_000;

fn append_inspection_args(args: &mut Vec<String>, selection: Option<&MediaSelection>) {
    args.extend(["--dump-single-json".into(), "--no-download".into()]);
    if let Some(selection) = selection {
        args.extend([
            "--yes-playlist".into(),
            "--no-flat-playlist".into(),
            "--playlist-items".into(),
            selection.playlist_index.to_string(),
        ]);
    } else {
        // Discover the bounded list without first extracting its first video.
        // A single-video URL still receives full format metadata with this flag.
        args.extend([
            "--flat-playlist".into(),
            "--lazy-playlist".into(),
            "--playlist-end".into(),
            (MAX_PLAYLIST_ENTRIES + 1).to_string(),
        ]);
    }
}

async fn run_fetch_info_command(
    url: &str,
    cookie_config: Option<&CookieConfig>,
    compat_config_path: Option<&str>,
    selection: Option<&MediaSelection>,
    use_twitter_syndication: bool,
    job: &DownloadJob,
) -> Result<std::process::Output, String> {
    let bin = job.required_runtime_tool("yt-dlp")?;
    let runtime_config = job.ytdlp_runtime_config()?;
    let mut args = Vec::new();
    append_ytdlp_runtime_args(&mut args, &runtime_config, compat_config_path);
    append_inspection_args(&mut args, selection);
    append_twitter_syndication_args(&mut args, url, use_twitter_syndication);
    let cookies = super::cookies::Cookies::prepare(cookie_config).await?;
    cookies.append_to(&mut args);
    args.push(url.to_string());

    let mut cmd = Command::new(&bin);
    cmd.kill_on_drop(true);
    cmd.args(&args);
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let child = job
        .spawn(&mut cmd, "yt-dlp", false)
        .await
        .map_err(ProcessSpawnError::into_message)?;
    wait_with_bounded_output(
        child,
        job,
        MAX_INSPECTION_OUTPUT_BYTES,
        MAX_STDERR_BYTES,
        INSPECTION_TIMEOUT,
    )
    .await
}

// The service owns one deadline covering admission, extraction, retry and decoding.
pub(crate) async fn inspect_url(
    url: &str,
    cookie_config: Option<&CookieConfig>,
    compat_config_path: Option<&str>,
    selection: Option<&MediaSelection>,
    job: &DownloadJob,
) -> Result<UrlInspection, AppError> {
    if let Some(selection) = selection {
        selection.validate().map_err(AppError::invalid)?;
    }
    validate_fetch_request(url, cookie_config, compat_config_path)
        .await
        .map_err(AppError::invalid)?;
    let mut output = run_fetch_info_command(
        url,
        cookie_config,
        compat_config_path,
        selection,
        false,
        job,
    )
    .await
    .map_err(inspection_failure)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if should_retry_with_twitter_syndication(url, &stderr) {
            output = run_fetch_info_command(
                url,
                cookie_config,
                compat_config_path,
                selection,
                true,
                job,
            )
            .await
            .map_err(inspection_failure)?;
        }
    }
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(error_for_fetch(&stderr, output.status.code()));
    }
    // Several inspections can finish together. Keep the async executor
    // available for cancellation and pipe draining while decoding each one.
    let url = url.to_owned();
    let selection = selection.cloned();
    let bytes = output.stdout;
    tokio::task::spawn_blocking(move || {
        metadata::parse_inspection(&url, &bytes, selection.as_ref())
    })
    .await
    .map_err(|_| AppError::internal("The metadata reader stopped unexpectedly."))?
    .map_err(inspection_failure)
}

fn inspection_failure(summary: String) -> AppError {
    AppError::new("inspection_failed", summary).retryable(true)
}

#[cfg(test)]
mod tests;
