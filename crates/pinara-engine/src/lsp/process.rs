#[cfg(windows)]
use std::sync::Arc;
use std::time::Duration;

use pinara_core::{LspError, LspProcessConfig, ProcessExitStatus};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};

#[cfg(windows)]
use crate::platform::windows::{CHILD_CREATION_FLAGS, WindowsJobGroup, resume_process_threads};

/// Separated stdio pipes of a spawned LSP server process.
///
/// `stdout` is reserved strictly for LSP JSON-RPC framing; `stderr` is drained concurrently
/// for diagnostic logs.
pub struct LspProcessPipes {
    pub stdin: ChildStdin,
    pub stdout: ChildStdout,
    pub stderr: ChildStderr,
}

/// Handle to the running LSP child process and its Windows Job Object process tree.
pub struct LspProcessHandle {
    child: Child,
    pid: Option<u32>,
    #[cfg(windows)]
    job_group: Arc<WindowsJobGroup>,
}

impl LspProcessHandle {
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    #[cfg(windows)]
    pub(crate) fn job_group(&self) -> Arc<WindowsJobGroup> {
        Arc::clone(&self.job_group)
    }

    pub async fn wait(&mut self) -> ProcessExitStatus {
        map_exit_status(self.child.wait().await)
    }

    /// Terminates the LSP server and all descendant processes (e.g. clangd `--query-driver`
    /// compiler probes) via Windows Job Object, then waits up to `grace` for kernel reap.
    pub async fn terminate_tree(&mut self, grace: Duration) -> (ProcessExitStatus, Option<String>) {
        let mut cleanup_error: Option<String> = None;

        #[cfg(windows)]
        if let Err(err) = self.job_group.terminate() {
            cleanup_error = Some(format!("TerminateJobObject failed: {err}"));
        }

        let _ = self.child.start_kill();
        let status = match tokio::time::timeout(grace, self.child.wait()).await {
            Ok(wait_res) => map_exit_status(wait_res),
            Err(_) => {
                let msg = "LSP child process did not exit within grace period after termination"
                    .to_string();
                if let Some(existing) = cleanup_error.as_mut() {
                    existing.push_str("; ");
                    existing.push_str(&msg);
                } else {
                    cleanup_error = Some(msg);
                }
                ProcessExitStatus::Terminated
            }
        };

        (status, cleanup_error)
    }
}

/// Spawns an LSP server directly via argv (never through a shell), attaching it to a
/// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` Windows Job Object while suspended so no grandchild
/// process can ever escape cleanup.
pub fn spawn_lsp_process(
    config: &LspProcessConfig,
) -> Result<(LspProcessPipes, LspProcessHandle), LspError> {
    let executable_display = config.executable.to_string_lossy().into_owned();

    let mut cmd = Command::new(&config.executable);
    cmd.args(&config.args)
        .current_dir(&config.working_directory)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    for (k, v) in &config.environment_overrides {
        cmd.env(k, v);
    }

    #[cfg(windows)]
    {
        cmd.creation_flags(CHILD_CREATION_FLAGS);
    }

    let mut child = cmd.spawn().map_err(|err| LspError::SpawnFailed {
        executable: executable_display.clone(),
        message: err.to_string(),
    })?;

    let pid = child.id();

    #[cfg(windows)]
    let job_group = {
        let job = match WindowsJobGroup::create() {
            Ok(job) => job,
            Err(err) => {
                let _ = child.start_kill();
                return Err(LspError::SpawnFailed {
                    executable: executable_display,
                    message: format!("failed to create Windows Job Object: {err}"),
                });
            }
        };

        let assign_res = match child.raw_handle() {
            Some(raw_handle) => job.assign_process(raw_handle),
            None => Err(std::io::Error::other(
                "LSP child process raw handle unavailable",
            )),
        };
        if let Err(err) = assign_res {
            let _ = child.start_kill();
            return Err(LspError::SpawnFailed {
                executable: executable_display,
                message: format!("failed to assign LSP child to Windows Job Object: {err}"),
            });
        }

        let resume_res = match pid {
            Some(pid) => resume_process_threads(pid),
            None => Err(std::io::Error::other("LSP child pid unavailable")),
        };
        if let Err(err) = resume_res {
            let _ = job.terminate();
            let _ = child.start_kill();
            return Err(LspError::SpawnFailed {
                executable: executable_display,
                message: format!("failed to resume suspended LSP child process: {err}"),
            });
        }

        Arc::new(job)
    };

    let Some(stdin) = child.stdin.take() else {
        let _ = child.start_kill();
        return Err(LspError::SpawnFailed {
            executable: executable_display,
            message: "failed to capture LSP child stdin pipe".to_string(),
        });
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.start_kill();
        return Err(LspError::SpawnFailed {
            executable: executable_display,
            message: "failed to capture LSP child stdout pipe".to_string(),
        });
    };
    let Some(stderr) = child.stderr.take() else {
        let _ = child.start_kill();
        return Err(LspError::SpawnFailed {
            executable: executable_display,
            message: "failed to capture LSP child stderr pipe".to_string(),
        });
    };

    tracing::debug!(
        pid = ?pid,
        executable = %executable_display,
        "spawned LSP server process"
    );

    Ok((
        LspProcessPipes {
            stdin,
            stdout,
            stderr,
        },
        LspProcessHandle {
            child,
            pid,
            #[cfg(windows)]
            job_group,
        },
    ))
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
