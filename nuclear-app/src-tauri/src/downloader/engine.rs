use super::command_args::build_download_args_with_runtime;
use super::conversion::{Plan, Target};
use super::embedded::{self, SourceCheck};
use super::errors::{
    classify_process_error, conversion_write_failed, should_retry_with_twitter_syndication,
    simple_error, DownloadErrorInfo,
};
use super::naming::path_to_string;
use super::probe::Probe;
use super::process::{wait_with_streamed_stdout, DownloadJob, ProcessSpawnError};
use super::progress::{ConversionProgress, ProgressPhase, TransferProgress};
use super::publication::{publish_staged_output, DownloadStage, ResolvedOutput};
use super::validation::height_limit;
use super::{validate_download_request, validate_output_directory};
use crate::app_error::AppError;
use crate::lifecycle::DownloadManager;
use crate::models::DownloadRequest;
use crate::notifications::DownloadNotifications;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;

#[derive(Debug)]
pub(crate) enum Transfer {
    Published(String),
    Convert(Arc<ConversionWork>),
}

#[derive(Debug)]
pub(crate) enum DownloadFailure {
    Cancelled,
    Failed(AppError),
}

pub(crate) type DownloadResult<T> = Result<T, DownloadFailure>;

impl From<DownloadErrorInfo> for DownloadFailure {
    fn from(error: DownloadErrorInfo) -> Self {
        Self::Failed(AppError::new(error.code, error.message).with_detail(error.detail))
    }
}

impl From<ProcessSpawnError> for DownloadFailure {
    fn from(error: ProcessSpawnError) -> Self {
        match error {
            ProcessSpawnError::Cancelled => Self::Cancelled,
            ProcessSpawnError::Failed(message) => simple_error("runtime_missing", message).into(),
        }
    }
}

async fn publish_output(
    staged_output: &Path,
    final_path: &Path,
    job: &DownloadJob,
    failure_code: &str,
) -> DownloadResult<String> {
    match publish_staged_output(staged_output, final_path, Some(job)).await {
        Ok(path) => Ok(path_to_string(&path)),
        Err(_) if job.is_cancelled() => Err(DownloadFailure::Cancelled),
        Err(error) => Err(simple_error(failure_code, error).into()),
    }
}

enum Attempt {
    Downloaded,
    RetryWithTwitterSyndication,
}

async fn run_download_attempt(
    notifications: &DownloadNotifications,
    download_id: &str,
    request: &DownloadRequest,
    staging_dir: &Path,
    job: &DownloadJob,
    use_twitter_syndication: bool,
) -> DownloadResult<Attempt> {
    if job.is_cancelled() {
        return Err(DownloadFailure::Cancelled);
    }

    let runtime_config = job
        .ytdlp_runtime_config()
        .map_err(|error| simple_error("runtime_missing", error))?;
    let cookies = super::cookies::Cookies::prepare(request.cookie_config.as_ref())
        .await
        .map_err(|error| simple_error("cookie_file_failed", error))?;
    let args = build_download_args_with_runtime(
        request,
        staging_dir,
        use_twitter_syndication,
        &runtime_config,
        &cookies,
    );

    let bin = job
        .required_runtime_tool("yt-dlp")
        .map_err(|error| simple_error("runtime_missing", error))?;
    let mut cmd = Command::new(&bin);
    cmd.kill_on_drop(true);
    cmd.args(&args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let child = job.spawn(&mut cmd, "yt-dlp", true).await?;

    let mut source = SourceCheck::new(request.selection.as_ref());
    let mut progress = TransferProgress::default();
    let output = wait_with_streamed_stdout(child, job, "yt-dlp", |line| {
        let update = source.observe(&line).map(|private| {
            if private {
                None
            } else {
                progress.push(download_id, &line)
            }
        });
        async move {
            if let Some(event) = update? {
                (notifications.progress)(event).await;
            }
            Ok(())
        }
    })
    .await
    .map_err(|error| {
        let code = if error == embedded::CHANGED {
            "staging_output_identity_mismatch"
        } else {
            "process_output_failed"
        };
        simple_error(code, error)
    })?;

    if output.cancelled || job.is_cancelled() {
        return Err(DownloadFailure::Cancelled);
    }
    if output.status.success() {
        return if source.confirmed() {
            Ok(Attempt::Downloaded)
        } else {
            Err(simple_error("staging_output_identity_mismatch", embedded::CHANGED).into())
        };
    }
    if !use_twitter_syndication
        && should_retry_with_twitter_syndication(&request.url, &output.stderr)
    {
        return Ok(Attempt::RetryWithTwitterSyndication);
    }
    Err(classify_process_error(&output.stderr, output.status.code(), Some(&request.format)).into())
}

async fn run_conversion(
    notifications: &DownloadNotifications,
    download_id: &str,
    work: &ConversionWork,
    job: &DownloadJob,
) -> DownloadResult<String> {
    let input_path = &work.output.input;
    let final_path = &work.output.destination;
    let duration_seconds = work.duration.as_secs_f64();
    let format = work.target.format();
    let staged_output = work.stage.directory.join(format!("converted.{format}"));
    (notifications.progress)(ProgressPhase::Conversion(0.0).event(download_id)).await;

    let ffmpeg = job
        .required_runtime_tool("ffmpeg")
        .map_err(|error| simple_error("runtime_missing", error))?;
    let fallback = work.target.full_encode();
    let mut plan = &work.plan;
    loop {
        let mut cmd = Command::new(&ffmpeg);
        cmd.kill_on_drop(true);
        cmd.args([
            "-y",
            "-hide_banner",
            "-nostdin",
            "-protocol_whitelist",
            "file",
            "-nostats",
            "-stats_period",
            "0.5",
            "-i",
        ]);
        cmd.arg(input_path);
        work.target.configure(plan, cmd.as_std_mut());
        cmd.arg(&staged_output);
        cmd.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        let child = job.spawn(&mut cmd, "ffmpeg", true).await?;

        let mut progress = ConversionProgress::default();
        let output = wait_with_streamed_stdout(child, job, "FFmpeg", |line| {
            let update = progress.push(&line, duration_seconds);
            async move {
                if let Some(progress) = update {
                    (notifications.progress)(
                        ProgressPhase::Conversion(progress).event(download_id),
                    )
                    .await;
                }
                Ok(())
            }
        })
        .await
        .map_err(|error| simple_error("process_output_failed", error))?;

        if output.cancelled || job.is_cancelled() {
            return Err(DownloadFailure::Cancelled);
        }

        if output.status.success() {
            return publish_output(&staged_output, final_path, job, "postprocess_failed").await;
        }
        // Full encoding can repair incompatible streams. It cannot fix a
        // locked file, a full volume or a filesystem size limit.
        if *plan == fallback || conversion_write_failed(&output.stderr) {
            return Err(
                classify_process_error(&output.stderr, output.status.code(), Some(format)).into(),
            );
        }
        plan = &fallback;
    }
}

#[derive(Debug)]
pub(crate) struct ConversionWork {
    stage: Arc<DownloadStage>,
    output: ResolvedOutput,
    target: Target,
    plan: Plan,
    duration: Duration,
}

impl ConversionWork {
    pub(crate) async fn convert(
        &self,
        notifications: &DownloadNotifications,
        id: &str,
        job: &DownloadJob,
        manager: &DownloadManager,
    ) -> DownloadResult<String> {
        let _permit = match manager.acquire_conversion(job).await {
            Ok(Some(permit)) => permit,
            Ok(None) => return Err(DownloadFailure::Cancelled),
            Err(error) => return Err(simple_error("conversion_scheduler_failed", error).into()),
        };
        run_conversion(notifications, id, self, job).await
    }

    pub(crate) async fn cleanup(&self, notifications: &DownloadNotifications) {
        self.stage.cleanup(notifications).await;
    }
}

async fn finish_transfer(
    notifications: &DownloadNotifications,
    download_id: &str,
    request: DownloadRequest,
    title: &str,
    stage: &Arc<DownloadStage>,
    job: &DownloadJob,
) -> DownloadResult<Transfer> {
    let format = request.format.clone();
    let limit = height_limit(&request.quality);
    let resolved = stage.resolve(request, title).await;
    if job.is_cancelled() {
        return Err(DownloadFailure::Cancelled);
    }
    let mut output = resolved?;
    let result = Probe::read(&output.input, &format, limit, job).await;
    if job.is_cancelled() {
        return Err(DownloadFailure::Cancelled);
    }
    let probe = result?;
    if format == "aac" {
        output.destination.set_extension(probe.aac_extension());
    }
    if let Some(target) = Target::for_format(&format) {
        let (plan, duration) = target
            .plan(output.native_container, &probe)
            .map_err(|error| simple_error("postprocess_failed", error))?;
        if plan != Plan::Publish {
            let work = ConversionWork {
                stage: stage.clone(),
                output,
                target,
                plan,
                duration,
            };
            // Audio extraction stays within its existing download permit.
            // A long video transcode must not stall an Opus-only request.
            if target == Target::Opus {
                return run_conversion(notifications, download_id, &work, job)
                    .await
                    .map(Transfer::Published);
            }
            (notifications.progress)(ProgressPhase::WaitingConversion.event(download_id)).await;
            return Ok(Transfer::Convert(Arc::new(work)));
        }
    }
    (notifications.progress)(ProgressPhase::Postprocess.event(download_id)).await;
    publish_output(&output.input, &output.destination, job, "publish_failed")
        .await
        .map(Transfer::Published)
}

pub(crate) async fn start_download(
    notifications: &DownloadNotifications,
    download_id: &str,
    mut request: DownloadRequest,
    title: &str,
    job: &DownloadJob,
) -> DownloadResult<Transfer> {
    if job.is_cancelled() {
        return Err(DownloadFailure::Cancelled);
    }
    let validated = validate_download_request(&request).await;
    if job.is_cancelled() {
        return Err(DownloadFailure::Cancelled);
    }
    validated.map_err(|error| simple_error("invalid_request", error))?;
    request.output_dir = validate_output_directory(&request.output_dir)
        .await
        .map_err(DownloadFailure::Failed)?;

    (notifications.progress)(ProgressPhase::Download(0.0).event(download_id)).await;

    if job.is_cancelled() {
        return Err(DownloadFailure::Cancelled);
    }
    let stage = DownloadStage::for_destination(&request.output_dir, download_id).await?;
    let mut use_twitter_syndication = false;
    let outcome = loop {
        if let Err(error) = stage.reset().await {
            return if job.is_cancelled() {
                Err(DownloadFailure::Cancelled)
            } else {
                Err(simple_error("staging_failed", error).into())
            };
        }
        match run_download_attempt(
            notifications,
            download_id,
            &request,
            &stage.directory,
            job,
            use_twitter_syndication,
        )
        .await
        {
            Ok(Attempt::Downloaded) => {
                break finish_transfer(notifications, download_id, request, title, &stage, job)
                    .await
            }
            Ok(Attempt::RetryWithTwitterSyndication) if !job.is_cancelled() => {
                // Only a first attempt can request this retry. Reset rechecks ownership.
                use_twitter_syndication = true;
            }
            Ok(Attempt::RetryWithTwitterSyndication) => break Err(DownloadFailure::Cancelled),
            Err(error) => break Err(error),
        }
    };
    if !matches!(outcome, Ok(Transfer::Convert(_))) {
        stage.cleanup(notifications).await;
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::{publish_output, DownloadFailure, DownloadJob};
    use crate::downloader::errors::DownloadErrorInfo;
    use crate::downloader::process::ProcessSpawnError;

    #[test]
    fn spawn_failure_and_cancellation_remain_distinct() {
        assert!(matches!(
            DownloadFailure::from(ProcessSpawnError::Cancelled),
            DownloadFailure::Cancelled
        ));
        let DownloadFailure::Failed(error) = DownloadFailure::from(ProcessSpawnError::Failed(
            "Failed to start yt-dlp: fixture failure".to_string(),
        )) else {
            panic!("expected spawn failure");
        };
        assert_eq!(error.code, "runtime_missing");
        assert_eq!(error.summary, "Failed to start yt-dlp: fixture failure");
    }

    #[tokio::test]
    async fn terminal_outcome_preserves_published_filename() {
        let folder = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&folder).unwrap();
        let staged = folder.join("staged.mp4");
        let requested = folder.join("clip.mp4");
        std::fs::write(&staged, b"download").unwrap();
        std::fs::write(&requested, b"original").unwrap();

        let published = publish_output(
            &staged,
            &requested,
            &DownloadJob::default(),
            "publish_failed",
        )
        .await
        .unwrap();
        assert_eq!(
            std::path::Path::new(&published),
            folder.join("clip (2).mp4")
        );
        assert_eq!(std::fs::read(&published).unwrap(), b"download");
        assert_eq!(std::fs::read(requested).unwrap(), b"original");
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn terminal_outcome_preserves_structured_failure() {
        let error = DownloadErrorInfo {
            code: "publish_failed".to_string(),
            message: "Could not publish the download.".to_string(),
            detail: "The destination volume rejected the atomic move.".to_string(),
        };

        let DownloadFailure::Failed(error) = DownloadFailure::from(error) else {
            panic!("expected failed outcome");
        };
        assert_eq!(error.code, "publish_failed");
        assert_eq!(error.summary, "Could not publish the download.");
        assert_eq!(
            error.detail.as_deref(),
            Some("The destination volume rejected the atomic move.")
        );
    }
}
