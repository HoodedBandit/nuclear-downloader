use crate::runtime::{self, YtdlpCommandConfig};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

#[cfg(windows)]
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
#[cfg(windows)]
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
#[cfg(windows)]
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
};
#[cfg(windows)]
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

#[derive(Debug, Eq, PartialEq)]
pub(super) enum ProcessSpawnError {
    Cancelled,
    Failed(String),
}

impl ProcessSpawnError {
    pub(super) fn into_message(self) -> String {
        match self {
            Self::Cancelled => "Operation was cancelled.".to_string(),
            Self::Failed(message) => message,
        }
    }
}

pub(super) const MAX_STDERR_BYTES: usize = 64 * 1024;
pub(super) const MAX_PROCESS_LINE_BYTES: usize = 64 * 1024;
const PROCESS_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;
#[cfg(windows)]
const CREATE_SUSPENDED: u32 = 0x00000004;
#[cfg(windows)]
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x00004000;

mod output;
#[cfg(test)]
use output::wait_with_bounded_output_and_drain;
pub(super) use output::{wait_with_bounded_output, wait_with_streamed_stdout};

#[derive(Clone, Default)]
pub(crate) struct DownloadJob {
    supervisor: Arc<ProcessSupervisor>,
    cancellation: CancellationToken,
}

#[derive(Default)]
struct ProcessSupervisor {
    runtime_tools: std::sync::Mutex<HashMap<String, runtime::RuntimeToolLease>>,
    // Cancellation must not terminate a suspended child during thread resumption.
    #[cfg(windows)]
    attachment: std::sync::Mutex<()>,
    #[cfg(windows)]
    process_job: std::sync::OnceLock<Result<WindowsProcessJob, String>>,
}

#[cfg(windows)]
struct WindowsProcessJob {
    handle: OwnedHandle,
}

#[cfg(windows)]
impl WindowsProcessJob {
    fn new() -> Result<Self, String> {
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(format!(
                "Failed to create Windows process job: {}",
                std::io::Error::last_os_error()
            ));
        }

        // SAFETY: CreateJobObjectW returned a new non-null handle for this caller.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        let mut information = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        information.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let configured = unsafe {
            SetInformationJobObject(
                handle.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                &information as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };

        if configured == 0 {
            return Err(format!(
                "Failed to configure Windows process job: {}",
                std::io::Error::last_os_error()
            ));
        }

        Ok(Self { handle })
    }

    fn assign(&self, child: &tokio::process::Child) -> Result<(), String> {
        let process_handle = child
            .raw_handle()
            .ok_or_else(|| "Downloader process did not expose a Windows handle.".to_string())?;
        let assigned =
            unsafe { AssignProcessToJobObject(self.handle.as_raw_handle(), process_handle) };
        if assigned == 0 {
            Err(format!(
                "Failed to attach downloader process to its Windows job: {}",
                std::io::Error::last_os_error()
            ))
        } else {
            Ok(())
        }
    }

    fn resume(&self, child: &tokio::process::Child) -> Result<(), String> {
        let process_id = child
            .id()
            .ok_or_else(|| "Downloader process did not expose a process ID.".to_string())?;
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(format!(
                "Failed to enumerate the suspended downloader process: {}",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: the snapshot was checked against INVALID_HANDLE_VALUE above.
        let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
        let mut entry = THREADENTRY32 {
            dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut found = false;
        let mut next = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
        while next != 0 {
            if entry.th32OwnerProcessID == process_id {
                found = true;
                let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
                if thread.is_null() {
                    return Err(format!(
                        "Failed to open the suspended downloader thread: {}",
                        std::io::Error::last_os_error()
                    ));
                }
                // SAFETY: OpenThread transferred a non-null handle. Keep it
                // alive until any resume error has been read.
                let thread = unsafe { OwnedHandle::from_raw_handle(thread) };
                if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
                    return Err(format!(
                        "Failed to resume the supervised downloader process: {}",
                        std::io::Error::last_os_error()
                    ));
                }
            }
            next = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
        }
        if found {
            Ok(())
        } else {
            Err("The suspended downloader process exposed no resumable thread.".into())
        }
    }

    fn terminate(&self) {
        unsafe {
            TerminateJobObject(self.handle.as_raw_handle(), 1);
        }
    }
}

impl DownloadJob {
    // An inspection has one worker. A deadline stops that worker and its
    // child processes without recording a user cancellation on the parent.
    pub(crate) fn inspection_worker(&self) -> Self {
        Self {
            supervisor: self.supervisor.clone(),
            cancellation: self.cancellation.child_token(),
        }
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }

    pub(crate) async fn cancelled(&self) {
        self.cancellation.cancelled().await;
    }

    pub(crate) fn cancel(&self) {
        #[cfg(windows)]
        let _attachment = self
            .supervisor
            .attachment
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.cancellation.cancel();
        self.terminate_processes();
    }

    pub(crate) fn terminate_processes(&self) {
        #[cfg(windows)]
        if let Some(Ok(job)) = self.supervisor.process_job.get() {
            job.terminate();
        }
    }

    fn runtime_tool(&self, name: &str) -> Result<Option<PathBuf>, String> {
        let mut leases = self
            .supervisor
            .runtime_tools
            .lock()
            .map_err(|_| "Runtime executable lease registry was poisoned.".to_string())?;
        if let Some(lease) = leases.get(name) {
            return Ok(Some(lease.path().to_path_buf()));
        }
        let Some(lease) = runtime::resolve_tool_lease(name)? else {
            return Ok(None);
        };
        let path = lease.path().to_path_buf();
        leases.insert(name.to_string(), lease);
        Ok(Some(path))
    }

    pub(super) fn required_runtime_tool(&self, name: &str) -> Result<PathBuf, String> {
        self.runtime_tool(name)?
            .ok_or_else(|| format!("Required runtime executable {name} was not found."))
    }

    pub(super) fn ytdlp_runtime_config(&self) -> Result<YtdlpCommandConfig, String> {
        let ffmpeg = self.required_runtime_tool("ffmpeg")?;
        Ok(YtdlpCommandConfig::new(&ffmpeg, self.runtime_tool("deno")?))
    }

    #[cfg(windows)]
    fn attach_process(
        &self,
        job: &WindowsProcessJob,
        child: &tokio::process::Child,
    ) -> Result<bool, String> {
        let _attachment = self
            .supervisor
            .attachment
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        job.assign(child)?;
        if self.is_cancelled() {
            return Ok(false);
        }
        job.resume(child)?;
        Ok(true)
    }

    pub(super) async fn spawn(
        &self,
        command: &mut Command,
        process_name: &str,
        below_normal_priority: bool,
    ) -> Result<tokio::process::Child, ProcessSpawnError> {
        if self.is_cancelled() {
            return Err(ProcessSpawnError::Cancelled);
        }
        // Pending entries need cancellation tokens, but no kernel handles.
        // Establish kill-on-close containment before creating the first child
        // and share that same job across subsequent probes and conversions.
        #[cfg(windows)]
        let process_job = {
            command.creation_flags(supervised_process_flags(below_normal_priority));
            self.supervisor
                .process_job
                .get_or_init(WindowsProcessJob::new)
                .as_ref()
                .map_err(|message| ProcessSpawnError::Failed(message.clone()))?
        };
        #[cfg(not(windows))]
        let _ = below_normal_priority;
        let mut child = command.spawn().map_err(|error| {
            ProcessSpawnError::Failed(format!("Failed to start {process_name}: {error}"))
        })?;
        #[cfg(windows)]
        let attached = self.attach_process(process_job, &child);
        #[cfg(not(windows))]
        let attached = Ok(!self.is_cancelled());
        match attached {
            Ok(true) => Ok(child),
            Ok(false) => {
                let _ = terminate_and_reap_child(&mut child, self, process_name).await;
                Err(ProcessSpawnError::Cancelled)
            }
            Err(error) => {
                let _ = terminate_and_reap_child(&mut child, self, process_name).await;
                Err(ProcessSpawnError::Failed(error))
            }
        }
    }
}

pub(crate) async fn run_supervised_probe(
    binary: &Path,
    arguments: &[&str],
    timeout: Duration,
    stdout_limit: usize,
    stderr_limit: usize,
) -> Result<std::process::Output, String> {
    let job = DownloadJob::default();
    let mut command = Command::new(binary);
    command
        .kill_on_drop(true)
        .args(arguments)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let child = job
        .spawn(&mut command, "runtime probe", false)
        .await
        .map_err(ProcessSpawnError::into_message)?;
    wait_with_bounded_output(
        child,
        &job,
        stdout_limit.min(MAX_PROCESS_LINE_BYTES),
        stderr_limit.min(MAX_PROCESS_LINE_BYTES),
        timeout,
    )
    .await
}

#[cfg(test)]
pub(crate) async fn test_run_supervised_absolute_child(
    job: &DownloadJob,
    executable: &Path,
    arguments: &[String],
    timeout: Duration,
    stdout_limit: usize,
    stderr_limit: usize,
) -> Result<std::process::Output, String> {
    if !executable.is_absolute() {
        return Err("Test supervisor executable must be an absolute path.".to_string());
    }
    let metadata = std::fs::symlink_metadata(executable)
        .map_err(|error| format!("Failed to inspect test supervisor executable: {error}"))?;
    if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
        return Err("Test supervisor executable must be a regular file.".to_string());
    }

    let mut command = Command::new(executable);
    command
        .kill_on_drop(true)
        .args(arguments)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let child = job
        .spawn(&mut command, "test supervised child", false)
        .await
        .map_err(ProcessSpawnError::into_message)?;
    wait_with_bounded_output(child, job, stdout_limit, stderr_limit, timeout).await
}

#[cfg(all(test, windows))]
pub(crate) struct TestInheritedPipeFixtureOptions<'a> {
    pub caller_root: &'a Path,
    pub parent_script: &'a str,
    pub descendant_script: &'a str,
    pub timeout: Duration,
    pub drain_timeout: Duration,
    pub stdout_limit: usize,
    pub stderr_limit: usize,
}

#[cfg(all(test, windows))]
pub(crate) async fn test_run_supervised_inherited_pipe_fixture(
    job: &DownloadJob,
    options: TestInheritedPipeFixtureOptions<'_>,
) -> Result<std::process::Output, String> {
    let (child, fixture_root) = tests::spawn_inherited_pipe_fixture(
        job,
        options.caller_root,
        options.parent_script,
        options.descendant_script,
    )
    .await?;
    let result = wait_with_bounded_output_and_drain(
        child,
        job,
        options.stdout_limit,
        options.stderr_limit,
        options.timeout,
        options.drain_timeout,
    )
    .await;
    let _ = std::fs::remove_dir_all(fixture_root);
    result
}

fn supervised_process_flags(below_normal_priority: bool) -> u32 {
    CREATE_NO_WINDOW
        | CREATE_SUSPENDED
        | if below_normal_priority {
            BELOW_NORMAL_PRIORITY_CLASS
        } else {
            0
        }
}

async fn terminate_and_reap_child(
    child: &mut tokio::process::Child,
    job: &DownloadJob,
    process_name: &str,
) -> Result<std::process::ExitStatus, String> {
    job.terminate_processes();
    let _ = child.start_kill();
    match tokio::time::timeout(PROCESS_DRAIN_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) => Ok(status),
        Ok(Err(error)) => Err(format!(
            "process_reap_failed: failed to reap {process_name}: {error}"
        )),
        Err(_) => Err(format!(
            "process_reap_timeout: timed out while reaping {process_name}"
        )),
    }
}

#[cfg(test)]
mod tests;
