use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use pinara_core::{
    OutputStream, ProcessExitStatus, ProcessOutputChunk, ProcessRequest, ProcessResult, TaskId,
};
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

#[cfg(windows)]
use crate::platform::windows::{CHILD_CREATION_FLAGS, WindowsJobGroup, resume_process_threads};

/// Cooperative & hard-kill cancellation token for `ProcessRunner`.
#[derive(Clone)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
    tx: Arc<watch::Sender<bool>>,
    rx: watch::Receiver<bool>,
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelToken {
    pub fn new() -> Self {
        let (tx, rx) = watch::channel(false);
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            tx: Arc::new(tx),
            rx,
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let _ = self.tx.send(true);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub async fn cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        let mut rx = self.rx.clone();
        while !*rx.borrow_and_update() {
            if rx.changed().await.is_err() {
                break;
            }
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct ProcessRunner;

impl ProcessRunner {
    pub fn new() -> Self {
        Self
    }

    /// Runs an external program directly via argv (no shell), draining stdout/stderr
    /// concurrently and enforcing cancellation, timeout, and Windows Job Object cleanup.
    pub async fn run(
        &self,
        request: ProcessRequest,
        cancel: CancelToken,
        chunk_tx: Option<mpsc::Sender<ProcessOutputChunk>>,
    ) -> ProcessResult {
        self.run_with_input(request, cancel, chunk_tx, None).await
    }

    /// Keep private payloads out of argv and close stdin after the last byte.
    pub(crate) async fn run_with_input(
        &self,
        request: ProcessRequest,
        cancel: CancelToken,
        chunk_tx: Option<mpsc::Sender<ProcessOutputChunk>>,
        input: Option<Vec<u8>>,
    ) -> ProcessResult {
        self.run_with_output_counter(request, cancel, chunk_tx, input, Arc::default())
            .await
    }

    pub(crate) async fn run_with_output_counter(
        &self,
        request: ProcessRequest,
        cancel: CancelToken,
        chunk_tx: Option<mpsc::Sender<ProcessOutputChunk>>,
        input: Option<Vec<u8>>,
        dropped: Arc<AtomicU64>,
    ) -> ProcessResult {
        let started = Instant::now();
        let executable_display = request.executable.to_string_lossy().into_owned();
        let args_display: Vec<String> = request
            .args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();

        if cancel.is_cancelled() {
            return empty_result(
                &request,
                executable_display,
                args_display,
                ProcessExitStatus::Cancelled,
                started.elapsed(),
                None,
                None,
            );
        }

        let mut cmd = Command::new(&request.executable);
        cmd.args(&request.args)
            .current_dir(&request.working_directory)
            .stdin(if input.is_some() {
                std::process::Stdio::piped()
            } else {
                std::process::Stdio::null()
            })
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);

        for k in &request.environment_removals {
            cmd.env_remove(k);
        }
        for (k, v) in &request.environment_overrides {
            cmd.env(k, v);
        }

        #[cfg(windows)]
        {
            cmd.creation_flags(CHILD_CREATION_FLAGS);
        }

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(err) => {
                return empty_result(
                    &request,
                    executable_display,
                    args_display,
                    ProcessExitStatus::SpawnFailed(err.to_string()),
                    started.elapsed(),
                    None,
                    None,
                );
            }
        };

        let pid = child.id();
        tracing::debug!(
            task_id = request.task_id.0,
            pid = ?pid,
            executable = %executable_display,
            "spawned external process"
        );

        #[cfg(windows)]
        let job_group = {
            let job = match WindowsJobGroup::create() {
                Ok(job) => job,
                Err(err) => {
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    return empty_result(
                        &request,
                        executable_display,
                        args_display,
                        ProcessExitStatus::SpawnFailed(format!(
                            "failed to create Windows Job Object: {err}"
                        )),
                        started.elapsed(),
                        pid,
                        None,
                    );
                }
            };

            let assign_res = match child.raw_handle() {
                Some(raw_handle) => job.assign_process(raw_handle),
                None => Err(std::io::Error::other(
                    "child process raw handle unavailable",
                )),
            };
            if let Err(err) = assign_res {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return empty_result(
                    &request,
                    executable_display,
                    args_display,
                    ProcessExitStatus::SpawnFailed(format!(
                        "failed to assign child to Windows Job Object: {err}"
                    )),
                    started.elapsed(),
                    pid,
                    None,
                );
            }

            let resume_res = match pid {
                Some(pid) => resume_process_threads(pid),
                None => Err(std::io::Error::other("child pid unavailable")),
            };
            if let Err(err) = resume_res {
                let _ = job.terminate();
                let _ = child.wait().await;
                return empty_result(
                    &request,
                    executable_display,
                    args_display,
                    ProcessExitStatus::SpawnFailed(format!(
                        "failed to resume suspended child process: {err}"
                    )),
                    started.elapsed(),
                    pid,
                    None,
                );
            }

            Some(job)
        };

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        let stdout_task = tokio::spawn(drain_pipe_counted(
            stdout_pipe,
            request.task_id,
            OutputStream::Stdout,
            request.output_limits.max_stdout_bytes,
            chunk_tx.clone(),
            dropped.clone(),
        ));
        let stderr_task = tokio::spawn(drain_pipe_counted(
            stderr_pipe,
            request.task_id,
            OutputStream::Stderr,
            request.output_limits.max_stderr_bytes,
            chunk_tx,
            dropped,
        ));

        let stdin = child.stdin.take();
        let mut job_cleanup_error: Option<String> = None;
        let status = if let Some(timeout) = request.timeout_policy.wall_timeout {
            tokio::select! {
                wait_res = feed_and_wait(&mut child, stdin, input) => map_exit_status(wait_res),
                () = cancel.cancelled() => {
                    terminate_process_tree(
                        &mut child,
                        #[cfg(windows)] job_group.as_ref(),
                        request.timeout_policy.kill_grace_period,
                        &mut job_cleanup_error,
                    ).await;
                    ProcessExitStatus::Cancelled
                }
                () = tokio::time::sleep(timeout) => {
                    terminate_process_tree(
                        &mut child,
                        #[cfg(windows)] job_group.as_ref(),
                        request.timeout_policy.kill_grace_period,
                        &mut job_cleanup_error,
                    ).await;
                    ProcessExitStatus::TimedOut
                }
            }
        } else {
            tokio::select! {
                wait_res = feed_and_wait(&mut child, stdin, input) => map_exit_status(wait_res),
                () = cancel.cancelled() => {
                    terminate_process_tree(
                        &mut child,
                        #[cfg(windows)] job_group.as_ref(),
                        request.timeout_policy.kill_grace_period,
                        &mut job_cleanup_error,
                    ).await;
                    ProcessExitStatus::Cancelled
                }
            }
        };

        // Ensure any lingering grandchildren are terminated when the task completes or drops.
        #[cfg(windows)]
        drop(job_group);

        let drain_grace = Duration::from_secs(2);
        let (stdout, stdout_truncated) = match tokio::time::timeout(drain_grace, stdout_task).await
        {
            Ok(Ok(data)) => data,
            _ => (Vec::new(), true),
        };
        let (stderr, stderr_truncated) = match tokio::time::timeout(drain_grace, stderr_task).await
        {
            Ok(Ok(data)) => data,
            _ => (Vec::new(), true),
        };

        ProcessResult {
            task_id: request.task_id,
            workspace_id: request.workspace_id,
            workspace_epoch: request.workspace_epoch,
            executable: executable_display,
            args: args_display,
            working_directory: request.working_directory,
            status,
            stdout,
            stderr,
            stdout_truncated,
            stderr_truncated,
            duration_ms: started.elapsed().as_millis() as u64,
            pid,
            job_cleanup_error,
        }
    }
}

async fn feed_and_wait(
    child: &mut tokio::process::Child,
    stdin: Option<tokio::process::ChildStdin>,
    input: Option<Vec<u8>>,
) -> std::io::Result<std::process::ExitStatus> {
    use tokio::io::AsyncWriteExt as _;
    let sent = if let (Some(mut pipe), Some(bytes)) = (stdin, input) {
        pipe.write_all(&bytes).await
    } else {
        Ok(())
    };
    let status = child.wait().await?;
    if status.success() {
        sent?;
    }
    Ok(status)
}

async fn terminate_process_tree(
    child: &mut tokio::process::Child,
    #[cfg(windows)] job: Option<&WindowsJobGroup>,
    grace: Duration,
    cleanup_error: &mut Option<String>,
) {
    #[cfg(windows)]
    if let Some(job) = job
        && let Err(err) = job.terminate()
    {
        *cleanup_error = Some(format!("TerminateJobObject failed: {err}"));
    }

    let _ = child.start_kill();
    if tokio::time::timeout(grace, child.wait()).await.is_err() {
        let msg = "child process did not exit within grace period after termination".to_string();
        if let Some(existing) = cleanup_error.as_mut() {
            existing.push_str("; ");
            existing.push_str(&msg);
        } else {
            *cleanup_error = Some(msg);
        }
    }
}

fn map_exit_status(wait_res: std::io::Result<std::process::ExitStatus>) -> ProcessExitStatus {
    match wait_res {
        Ok(exit) => match exit.code() {
            Some(code) => ProcessExitStatus::Exited(code),
            None => ProcessExitStatus::Terminated,
        },
        Err(err) => ProcessExitStatus::SpawnFailed(err.to_string()),
    }
}

fn empty_result(
    request: &ProcessRequest,
    executable: String,
    args: Vec<String>,
    status: ProcessExitStatus,
    elapsed: Duration,
    pid: Option<u32>,
    job_cleanup_error: Option<String>,
) -> ProcessResult {
    ProcessResult {
        task_id: request.task_id,
        workspace_id: request.workspace_id,
        workspace_epoch: request.workspace_epoch,
        executable,
        args,
        working_directory: request.working_directory.clone(),
        status,
        stdout: Vec::new(),
        stderr: Vec::new(),
        stdout_truncated: false,
        stderr_truncated: false,
        duration_ms: elapsed.as_millis() as u64,
        pid,
        job_cleanup_error,
    }
}

pub(crate) async fn drain_pipe<R: AsyncRead + Unpin>(
    pipe: Option<R>,
    task_id: TaskId,
    stream: OutputStream,
    limit: usize,
    chunk_tx: Option<mpsc::Sender<ProcessOutputChunk>>,
) -> (Vec<u8>, bool) {
    drain_pipe_counted(pipe, task_id, stream, limit, chunk_tx, Arc::default()).await
}

pub(crate) async fn drain_pipe_counted<R: AsyncRead + Unpin>(
    pipe: Option<R>,
    task_id: TaskId,
    stream: OutputStream,
    limit: usize,
    chunk_tx: Option<mpsc::Sender<ProcessOutputChunk>>,
    dropped: Arc<AtomicU64>,
) -> (Vec<u8>, bool) {
    let Some(mut reader) = pipe else {
        return (Vec::new(), false);
    };

    let mut collected = Vec::new();
    let mut truncated = false;
    let mut buf = [0u8; 4096];
    let mut pending = Vec::new();

    loop {
        match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                let slice = &buf[..n];
                if collected.len() < limit {
                    let remaining = limit - collected.len();
                    let take = remaining.min(n);
                    collected.extend_from_slice(&slice[..take]);
                    if take < n {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }

                if let Some(tx) = &chunk_tx {
                    pending.extend_from_slice(slice);
                    emit_output(&mut pending, false, tx, task_id, stream, &dropped);
                }
            }
            Err(_) => {
                truncated = true;
                break;
            }
        }
    }

    if let Some(tx) = &chunk_tx {
        emit_output(&mut pending, true, tx, task_id, stream, &dropped);
    }
    (collected, truncated)
}

/// Keep partial lines across pipe reads. Long lines advance in bounded segments.
pub(crate) fn output_segment_len(bytes: &[u8], final_flush: bool) -> usize {
    if final_flush {
        return bytes.len();
    }
    if let Some(nl) = bytes.iter().rposition(|&b| b == b'\n') {
        return nl + 1;
    }
    if bytes.len() < 64 * 1024 {
        return 0;
    }
    match std::str::from_utf8(bytes) {
        Ok(_) => bytes.len(),
        Err(error) if error.error_len().is_none() => error.valid_up_to(),
        Err(_) => bytes
            .iter()
            .rposition(u8::is_ascii)
            .map_or(bytes.len() & !1, |i| i + 1),
    }
}

fn emit_output(
    pending: &mut Vec<u8>,
    final_flush: bool,
    tx: &mpsc::Sender<ProcessOutputChunk>,
    task_id: TaskId,
    stream: OutputStream,
    dropped: &AtomicU64,
) {
    let len = output_segment_len(pending, final_flush);
    if len == 0 {
        return;
    }
    let bytes: Vec<_> = pending.drain(..len).collect();
    let text_lossy = crate::platform::decode_process_output_mixed(&bytes);
    if tx
        .try_send(ProcessOutputChunk {
            task_id,
            stream,
            bytes,
            text_lossy,
        })
        .is_err()
    {
        dropped.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinara_core::OutputLimits;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn streamed_chinese_filename_survives_every_split() {
        let text = "src/中文目录/main.c: error\n";
        for split in 0..=text.len() {
            let (tx, mut rx) = mpsc::channel(4);
            let dropped = AtomicU64::new(0);
            let mut pending = text.as_bytes()[..split].to_vec();
            emit_output(
                &mut pending,
                false,
                &tx,
                TaskId(1),
                OutputStream::Stdout,
                &dropped,
            );
            pending.extend_from_slice(&text.as_bytes()[split..]);
            emit_output(
                &mut pending,
                true,
                &tx,
                TaskId(1),
                OutputStream::Stdout,
                &dropped,
            );
            let mut actual = String::new();
            while let Ok(chunk) = rx.try_recv() {
                actual.push_str(&chunk.text_lossy);
            }
            assert_eq!(actual, text, "split {split}");
            assert_eq!(dropped.load(Ordering::Relaxed), 0);
        }
    }

    #[test]
    fn long_output_keeps_incomplete_utf8_bytes() {
        let mut pending = vec![b'x'; 64 * 1024 - 1];
        pending.extend_from_slice(&"中".as_bytes()[..1]);
        assert_eq!(output_segment_len(&pending, false), 64 * 1024 - 1);
        assert_eq!(output_segment_len(b"unterminated", true), 12);
    }

    #[tokio::test]
    async fn pipe_drain_marks_only_incomplete_output_and_reads_to_eof() {
        let data = vec![b'x'; 8192];
        for (limit, truncated) in [(0, true), (8191, true), (8192, false), (8193, false)] {
            let mut reader = data.as_slice();
            let (output, was_truncated) = drain_pipe(
                Some(&mut reader),
                TaskId(0),
                OutputStream::Stdout,
                limit,
                None,
            )
            .await;
            assert_eq!(output, data[..limit.min(data.len())]);
            assert_eq!(was_truncated, truncated);
            assert!(reader.is_empty());
        }
    }

    #[tokio::test]
    async fn collects_stdout_and_stderr_from_real_windows_process() {
        let runner = ProcessRunner::new();
        let req = ProcessRequest::new(TaskId(1), "cmd.exe", std::env::current_dir().unwrap())
            .args(["/C", "echo pinara-stdout && echo pinara-stderr 1>&2"]);

        let res = runner.run(req, CancelToken::new(), None).await;
        assert!(res.is_success(), "expected exit 0, got {:?}", res.status);
        assert!(res.stdout_lossy().contains("pinara-stdout"));
        assert!(res.stderr_lossy().contains("pinara-stderr"));
        assert!(!res.stdout_truncated);
        assert!(!res.stderr_truncated);
    }

    #[tokio::test]
    async fn nonzero_exit_is_failure_and_preserves_output() {
        let runner = ProcessRunner::new();
        let req = ProcessRequest::new(TaskId(2), "cmd.exe", std::env::current_dir().unwrap())
            .args(["/C", "echo fake success && exit /b 7"]);

        let res = runner.run(req, CancelToken::new(), None).await;
        assert_eq!(res.status, ProcessExitStatus::Exited(7));
        assert!(!res.is_success());
        assert!(res.stdout_lossy().contains("fake success"));
    }

    #[tokio::test]
    async fn handles_chinese_and_space_working_directory() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("pinara 进程 目录-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create chinese dir");

        let runner = ProcessRunner::new();
        let req = ProcessRequest::new(TaskId(3), "cmd.exe", dir.clone()).args(["/C", "cd"]);
        let res = runner.run(req, CancelToken::new(), None).await;
        assert!(res.is_success(), "status={:?}", res.status);
        assert!(res.stdout_lossy().trim().len() > 3);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn enforces_output_limits_without_deadlocking_pipe() {
        let runner = ProcessRunner::new();
        let req = ProcessRequest::new(
            TaskId(4),
            "powershell.exe",
            std::env::current_dir().unwrap(),
        )
        .args([
            "-NoProfile",
            "-Command",
            "1..500 | ForEach-Object { [Console]::Out.WriteLine('A' * 64); [Console]::Error.WriteLine('B' * 64) }",
        ])
        .output_limits(OutputLimits {
            max_stdout_bytes: 512,
            max_stderr_bytes: 512,
        });

        let res = runner.run(req, CancelToken::new(), None).await;
        assert!(res.is_success());
        assert_eq!(res.stdout.len(), 512);
        assert_eq!(res.stderr.len(), 512);
        assert!(res.stdout_truncated);
        assert!(res.stderr_truncated);
    }

    #[tokio::test]
    async fn timeout_kills_long_running_process() {
        let runner = ProcessRunner::new();
        let req = ProcessRequest::new(
            TaskId(5),
            "powershell.exe",
            std::env::current_dir().unwrap(),
        )
        .args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"])
        .timeout(Some(Duration::from_millis(600)));

        let started = Instant::now();
        let res = runner.run(req, CancelToken::new(), None).await;
        assert_eq!(res.status, ProcessExitStatus::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn cancel_terminates_parent_and_grandchild_via_job_object() {
        use crate::platform::windows::is_process_alive;

        let runner = ProcessRunner::new();
        let cancel = CancelToken::new();
        let (tx, mut rx) = mpsc::channel(32);

        // Parent powershell spawns a sleeping grandchild powershell and emits GRANDCHILD_PID=<pid>.
        let script = r#"
$gc = Start-Process -FilePath powershell.exe -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 60' -PassThru -WindowStyle Hidden
Write-Output ("GRANDCHILD_PID=" + $gc.Id)
[Console]::Out.Flush()
Start-Sleep -Seconds 60
"#;
        let req = ProcessRequest::new(TaskId(6), "powershell.exe", PathBuf::from("."))
            .args(["-NoProfile", "-Command", script])
            .timeout(Some(Duration::from_secs(30)));

        let cancel_trigger = cancel.clone();
        let runner_handle = tokio::spawn(async move { runner.run(req, cancel, Some(tx)).await });

        let mut grandchild_pid: Option<u32> = None;
        let mut accumulated = String::new();
        let deadline = tokio::time::sleep(Duration::from_secs(10));
        tokio::pin!(deadline);

        loop {
            tokio::select! {
                Some(chunk) = rx.recv() => {
                    accumulated.push_str(&chunk.text_lossy);
                    for line in accumulated.lines() {
                        if let Some(pid_str) = line.trim().strip_prefix("GRANDCHILD_PID=")
                            && let Ok(pid) = pid_str.trim().parse::<u32>()
                        {
                            grandchild_pid = Some(pid);
                        }
                    }
                    if grandchild_pid.is_some() {
                        break;
                    }
                }
                () = &mut deadline => break,
            }
        }

        let gc_pid = grandchild_pid.expect("must observe spawned grandchild pid");
        assert!(
            is_process_alive(gc_pid),
            "grandchild should be alive before cancel"
        );

        let cancel_started = Instant::now();
        cancel_trigger.cancel();

        let result = runner_handle.await.expect("runner join");
        assert_eq!(result.status, ProcessExitStatus::Cancelled);
        assert!(
            cancel_started.elapsed() < Duration::from_secs(3),
            "cancellation took too long: {:?}",
            cancel_started.elapsed()
        );

        // Allow OS a brief moment to reap handles
        tokio::time::sleep(Duration::from_millis(200)).await;
        if let Some(parent_pid) = result.pid {
            assert!(
                !is_process_alive(parent_pid),
                "parent pid {parent_pid} still alive"
            );
        }
        assert!(
            !is_process_alive(gc_pid),
            "grandchild pid {gc_pid} escaped Windows Job Object!"
        );
    }
}
