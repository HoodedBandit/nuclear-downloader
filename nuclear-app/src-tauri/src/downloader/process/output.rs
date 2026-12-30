use super::{
    terminate_and_reap_child, DownloadJob, MAX_PROCESS_LINE_BYTES, MAX_STDERR_BYTES,
    PROCESS_DRAIN_TIMEOUT,
};
use std::collections::VecDeque;
use std::future::Future;
use std::process::ExitStatus;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdout};

const MAX_STDERR_LINES: usize = 256;

struct TailBuffer {
    lines: VecDeque<String>,
    bytes: usize,
}

impl TailBuffer {
    fn new() -> Self {
        Self {
            lines: VecDeque::new(),
            bytes: 0,
        }
    }

    fn push(&mut self, line: String) {
        self.bytes += line.len();
        self.lines.push_back(line);

        // Joining the tail adds a newline between each pair of retained lines.
        while self.lines.len() > MAX_STDERR_LINES
            || self.bytes + self.lines.len().saturating_sub(1) > MAX_STDERR_BYTES
        {
            if let Some(removed) = self.lines.pop_front() {
                self.bytes = self.bytes.saturating_sub(removed.len());
            } else {
                break;
            }
        }
    }

    fn into_string(mut self) -> String {
        self.lines.make_contiguous().join("\n")
    }
}

enum ProcessResult<T> {
    Finished(ExitStatus, T),
    Cancelled(ExitStatus),
}

/// Keep both pipe readers (including a partially read line or a blocked
/// callback) alive across child exit. If the pipes close first, the execution
/// timeout still applies. After exit only the independent drain limit applies.
async fn wait_for_exit_and_output<T>(
    child: &mut Child,
    process_name: &str,
    timeout: Option<Duration>,
    drain_timeout: Duration,
    output: impl Future<Output = Result<T, String>>,
) -> Result<(ExitStatus, T), String> {
    let wait = async {
        let status = match timeout {
            Some(limit) => tokio::time::timeout(limit, child.wait())
                .await
                .map_err(|_| "process_timeout: operation timed out".to_string())?,
            None => child.wait().await,
        };
        status.map_err(|error| {
            format!("process_wait_failed: failed to wait for {process_name}: {error}")
        })
    };
    tokio::pin!(wait, output);
    tokio::select! {
        biased;
        status = &mut wait => {
            let status = status?;
            let data = tokio::time::timeout(drain_timeout, output)
                .await
                .map_err(|_| "process_drain_timeout: process output or progress callback did not finish".to_string())??;
            Ok((status, data))
        }
        data = &mut output => {
            let data = data?;
            Ok((wait.await?, data))
        }
    }
}

async fn supervise<T, F>(
    mut child: Child,
    job: &DownloadJob,
    process_name: &str,
    timeout: Option<Duration>,
    drain_timeout: Duration,
    read: impl FnOnce(ChildStdout, ChildStderr) -> F,
) -> Result<ProcessResult<T>, String>
where
    F: Future<Output = Result<T, String>>,
{
    let (stdout, stderr) = match (child.stdout.take(), child.stderr.take()) {
        (Some(stdout), Some(stderr)) => (stdout, stderr),
        _ => {
            terminate_and_reap_child(&mut child, job, process_name).await?;
            return Err(format!("Failed to capture {process_name} output pipes."));
        }
    };
    // The supervisor owns the readers. Leaving this select drops both
    // futures, so no detached reader can outlive cancellation or a failure.
    let result = tokio::select! {
        biased;
        _ = job.cancelled() => None,
        result = wait_for_exit_and_output(
            &mut child, process_name, timeout, drain_timeout, read(stdout, stderr),
        ) => Some(result),
    };
    match result {
        Some(Ok((status, data))) => Ok(ProcessResult::Finished(status, data)),
        Some(Err(error)) => {
            terminate_and_reap_child(&mut child, job, process_name).await?;
            Err(error)
        }
        None => {
            let status = terminate_and_reap_child(&mut child, job, process_name).await?;
            Ok(ProcessResult::Cancelled(status))
        }
    }
}

#[derive(Debug)]
pub(in crate::downloader) struct StreamedProcessOutput {
    pub(in crate::downloader) status: ExitStatus,
    pub(in crate::downloader) stderr: String,
    pub(in crate::downloader) cancelled: bool,
}

pub(in crate::downloader) async fn wait_with_streamed_stdout<F, Fut>(
    child: Child,
    job: &DownloadJob,
    process_name: &str,
    mut on_stdout_line: F,
) -> Result<StreamedProcessOutput, String>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let result = supervise(
        child,
        job,
        process_name,
        None,
        PROCESS_DRAIN_TIMEOUT,
        move |stdout, stderr| async move {
            let progress = async move {
                let mut reader = BufReader::new(stdout);
                while let Some(line) = read_bounded_line(&mut reader, "stdout").await? {
                    on_stdout_line(line).await?;
                }
                Ok(())
            };
            let ((), tail) = tokio::try_join!(progress, read_stderr_tail(stderr))?;
            Ok(tail)
        },
    )
    .await?;
    let (status, stderr, cancelled) = match result {
        ProcessResult::Finished(status, tail) => (status, tail, false),
        ProcessResult::Cancelled(status) => (status, String::new(), true),
    };
    Ok(StreamedProcessOutput {
        status,
        stderr,
        cancelled,
    })
}

async fn read_stderr_tail(stderr: ChildStderr) -> Result<String, String> {
    let mut reader = BufReader::new(stderr);
    let mut tail = TailBuffer::new();
    while let Some(line) = read_bounded_line(&mut reader, "stderr").await? {
        tail.push(line);
    }
    Ok(tail.into_string())
}

async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    stream: &str,
) -> Result<Option<String>, String> {
    let mut bytes = Vec::new();
    let count = reader
        .take(MAX_PROCESS_LINE_BYTES as u64 + 1)
        .read_until(b'\n', &mut bytes)
        .await
        .map_err(|error| format!("process_output_failed: could not read {stream}: {error}"))?;
    if count == 0 {
        return Ok(None);
    }
    if count > MAX_PROCESS_LINE_BYTES {
        return Err(format!(
            "process_output_limit: {stream} contained a line larger than 64 KiB"
        ));
    }
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
    }
    Ok(Some(String::from_utf8(bytes).unwrap_or_else(|invalid| {
        String::from_utf8_lossy(invalid.as_bytes()).into_owned()
    })))
}

async fn read_stream_bounded<R: AsyncRead + Unpin>(
    reader: R,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    // JSON is a single document and can exceed the streamed-line budget.
    // Read at most one byte beyond the document limit to detect overflow
    // without waiting for EOF from a still-running producer.
    let mut retained = Vec::new();
    let mut limited = reader.take((max_bytes as u64).saturating_add(1));
    limited
        .read_to_end(&mut retained)
        .await
        .map_err(|error| format!("Failed to read process output: {error}"))?;
    if retained.len() > max_bytes {
        return Err(format!(
            "process_output_limit: output exceeded the {max_bytes}-byte limit"
        ));
    }
    Ok(retained)
}

pub(in crate::downloader) async fn wait_with_bounded_output(
    child: Child,
    job: &DownloadJob,
    stdout_limit: usize,
    stderr_limit: usize,
    timeout: Duration,
) -> Result<std::process::Output, String> {
    wait_with_bounded_output_and_drain(
        child,
        job,
        stdout_limit,
        stderr_limit,
        timeout,
        PROCESS_DRAIN_TIMEOUT,
    )
    .await
}

pub(super) async fn wait_with_bounded_output_and_drain(
    child: Child,
    job: &DownloadJob,
    stdout_limit: usize,
    stderr_limit: usize,
    timeout: Duration,
    drain_timeout: Duration,
) -> Result<std::process::Output, String> {
    match supervise(
        child,
        job,
        "process",
        Some(timeout),
        drain_timeout,
        |stdout, stderr| async move {
            tokio::try_join!(
                read_stream_bounded(stdout, stdout_limit),
                read_stream_bounded(stderr, stderr_limit)
            )
        },
    )
    .await?
    {
        ProcessResult::Finished(status, (stdout, stderr)) => Ok(std::process::Output {
            status,
            stdout,
            stderr,
        }),
        ProcessResult::Cancelled(_) => {
            Err("process_cancelled: operation was cancelled".to_string())
        }
    }
}

#[cfg(test)]
mod captured_output_tests {
    use super::{read_bounded_line, read_stream_bounded, MAX_PROCESS_LINE_BYTES};

    #[test]
    fn stderr_tail_counts_separators_and_preserves_the_last_line() {
        let mut tail = super::TailBuffer::new();
        for index in 0..super::MAX_STDERR_LINES {
            tail.push(format!("{index:0256}"));
        }
        let text = tail.into_string();
        assert!(text.len() <= super::MAX_STDERR_BYTES);
        assert!(text.ends_with("255"));
        assert_eq!(text.lines().count(), 255);
    }

    #[tokio::test]
    async fn captured_json_can_exceed_progress_line_limit_within_aggregate_budget() {
        let bytes = serde_json::to_vec(&serde_json::json!({
            "entries": vec!["metadata"; MAX_PROCESS_LINE_BYTES / 4]
        }))
        .unwrap();
        assert!(bytes.len() > MAX_PROCESS_LINE_BYTES);
        assert_eq!(
            read_stream_bounded(bytes.as_slice(), bytes.len())
                .await
                .unwrap(),
            bytes
        );
        let error = read_stream_bounded(bytes.as_slice(), bytes.len() - 1)
            .await
            .unwrap_err();
        assert!(error.starts_with("process_output_limit:"));
    }

    #[tokio::test]
    async fn bounded_progress_preserves_crlf_and_final_fragments_and_rejects_overflow() {
        let mut reader = &b"one\r\n\nlast\xff"[..];
        for expected in ["one", "", "last\u{fffd}"] {
            assert_eq!(
                read_bounded_line(&mut reader, "stdout")
                    .await
                    .unwrap()
                    .as_deref(),
                Some(expected)
            );
        }
        assert!(read_bounded_line(&mut reader, "stdout")
            .await
            .unwrap()
            .is_none());

        let bytes = vec![b'x'; MAX_PROCESS_LINE_BYTES + 1];
        for stream in ["stdout", "stderr"] {
            let error = read_bounded_line(&mut bytes.as_slice(), stream)
                .await
                .unwrap_err();
            assert!(error.starts_with("process_output_limit:"));
        }
    }
}
