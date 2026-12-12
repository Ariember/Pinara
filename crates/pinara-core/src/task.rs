use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TaskId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WorkspaceId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WorkspaceEpoch(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputStream {
    Stdout,
    Stderr,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessOutputChunk {
    pub task_id: TaskId,
    pub stream: OutputStream,
    pub bytes: Vec<u8>,
    pub text_lossy: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputLimits {
    pub max_stdout_bytes: usize,
    pub max_stderr_bytes: usize,
}

impl Default for OutputLimits {
    fn default() -> Self {
        Self {
            max_stdout_bytes: 4 * 1024 * 1024,
            max_stderr_bytes: 4 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeoutPolicy {
    pub wall_timeout: Option<Duration>,
    pub kill_grace_period: Duration,
}

impl Default for TimeoutPolicy {
    fn default() -> Self {
        Self {
            wall_timeout: Some(Duration::from_secs(120)),
            kill_grace_period: Duration::from_millis(1500),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProcessRequest {
    pub task_id: TaskId,
    pub workspace_id: WorkspaceId,
    pub workspace_epoch: WorkspaceEpoch,
    pub executable: OsString,
    pub args: Vec<OsString>,
    pub working_directory: PathBuf,
    pub environment_overrides: BTreeMap<OsString, OsString>,
    pub environment_removals: Vec<OsString>,
    pub timeout_policy: TimeoutPolicy,
    pub output_limits: OutputLimits,
}

impl ProcessRequest {
    pub fn new(
        task_id: TaskId,
        executable: impl Into<OsString>,
        working_directory: impl Into<PathBuf>,
    ) -> Self {
        Self {
            task_id,
            workspace_id: WorkspaceId(0),
            workspace_epoch: WorkspaceEpoch(0),
            executable: executable.into(),
            args: Vec::new(),
            working_directory: working_directory.into(),
            environment_overrides: BTreeMap::new(),
            environment_removals: Vec::new(),
            timeout_policy: TimeoutPolicy::default(),
            output_limits: OutputLimits::default(),
        }
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    pub fn timeout(mut self, timeout: Option<Duration>) -> Self {
        self.timeout_policy.wall_timeout = timeout;
        self
    }

    pub fn output_limits(mut self, limits: OutputLimits) -> Self {
        self.output_limits = limits;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProcessExitStatus {
    Exited(i32),
    TimedOut,
    Cancelled,
    SpawnFailed(String),
    Terminated,
}

impl ProcessExitStatus {
    pub fn label(&self) -> String {
        match self {
            Self::Exited(code) => crate::tr!("core.misc.process_exit_code", code = code),
            Self::TimedOut => crate::tr!("core.build.failure_timed_out").to_owned(),
            Self::Cancelled => crate::tr!("core.misc.process_cancelled").to_owned(),
            Self::SpawnFailed(error) => crate::tr!("core.misc.process_spawn_failed", error = error),
            Self::Terminated => crate::tr!("core.misc.process_terminated").to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessResult {
    pub task_id: TaskId,
    pub workspace_id: WorkspaceId,
    pub workspace_epoch: WorkspaceEpoch,
    pub executable: String,
    pub args: Vec<String>,
    pub working_directory: PathBuf,
    pub status: ProcessExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub duration_ms: u64,
    pub pid: Option<u32>,
    pub job_cleanup_error: Option<String>,
}

impl ProcessResult {
    pub fn is_success(&self) -> bool {
        matches!(self.status, ProcessExitStatus::Exited(0))
    }

    pub fn stdout_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    pub fn stderr_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_code_nonzero_is_never_success_even_if_stdout_says_success() {
        let res = ProcessResult {
            task_id: TaskId(1),
            workspace_id: WorkspaceId(0),
            workspace_epoch: WorkspaceEpoch(0),
            executable: "tool".into(),
            args: vec![],
            working_directory: PathBuf::from("."),
            status: ProcessExitStatus::Exited(1),
            stdout: b"Build SUCCESS!\n".to_vec(),
            stderr: Vec::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            duration_ms: 10,
            pid: Some(1234),
            job_cleanup_error: None,
        };
        assert!(!res.is_success());
    }
}
