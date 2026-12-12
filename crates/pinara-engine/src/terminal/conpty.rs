//! Real Windows ConPTY pseudo-terminal session with Windows Job Object process-tree cleanup.

use std::path::PathBuf;

use pinara_core::TerminalSize;

/// Launch parameters for a new integrated terminal session.
#[derive(Debug, Clone)]
pub struct TerminalSpawnRequest {
    /// Launch command (executable plus optional arguments, e.g. `powershell.exe` or
    /// `"C:\Program Files\Git\bin\bash.exe" --login -i`).
    pub command: String,
    pub environment: std::sync::Arc<std::collections::BTreeMap<String, String>>,
    /// Initial working directory (defaults to current directory / user home when omitted or invalid).
    pub cwd: Option<PathBuf>,
    /// Initial pseudo-console grid size.
    pub size: TerminalSize,
}

/// Asynchronous events streamed from a running terminal session to the UI.
#[derive(Debug, Clone)]
pub enum TerminalEvent {
    Output(Vec<u8>),
    Exited(i32),
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::TerminalSession;

#[cfg(not(windows))]
mod imp {
    use pinara_core::{PinaraError, TerminalSize};
    use tokio::sync::mpsc;

    use super::{TerminalEvent, TerminalSpawnRequest};

    pub struct TerminalSession;

    impl TerminalSession {
        pub fn spawn(
            _request: TerminalSpawnRequest,
        ) -> Result<(Self, mpsc::Receiver<TerminalEvent>), PinaraError> {
            Err(PinaraError::InvalidState(
                pinara_core::tr!("engine.io.conpty_platform_unsupported").to_string(),
            ))
        }

        pub fn pid(&self) -> u32 {
            0
        }

        pub fn write(&self, _data: Vec<u8>) -> bool {
            false
        }

        pub fn resize(&self, _size: TerminalSize) {}

        pub fn terminate(&self) {}
    }
}

#[cfg(not(windows))]
pub use imp::TerminalSession;

#[cfg(all(test, windows))]
mod tests {
    use std::time::{Duration, Instant};

    use pinara_core::{DEFAULT_TERMINAL_SCROLLBACK_LINES, TerminalScreen, TerminalSize};

    use super::*;
    use crate::platform::windows::is_process_alive;

    #[tokio::test]
    async fn conpty_runs_real_powershell_command_and_captures_output() {
        let (session, mut rx) = TerminalSession::spawn(TerminalSpawnRequest {
            environment: std::collections::BTreeMap::from([(
                "PINARA_PTY_TEST".into(),
                "PINARA_PTY_OK_12345".into(),
            )])
            .into(),
            command: "powershell.exe -NoLogo -NoProfile".to_string(),
            cwd: std::env::current_dir().ok(),
            size: TerminalSize::new(100, 24),
        })
        .expect("spawn PowerShell ConPTY");

        assert!(session.pid() > 0);
        assert!(session.write(b"Write-Output $env:PINARA_PTY_TEST; exit 0\r".to_vec()));

        let mut screen = TerminalScreen::new(
            TerminalSize::new(100, 24),
            DEFAULT_TERMINAL_SCROLLBACK_LINES,
        );
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut saw_marker = false;
        let mut exited_code = None;

        while Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(TerminalEvent::Output(bytes))) => {
                    screen.process_bytes(&bytes);
                    for reply in screen.take_pending_replies() {
                        let _ = session.write(reply);
                    }
                    if screen.dump_plain_text().contains("PINARA_PTY_OK_12345") {
                        saw_marker = true;
                    }
                }
                Ok(Some(TerminalEvent::Exited(code))) => {
                    exited_code = Some(code);
                    break;
                }
                Ok(None) => break,
                Err(_) => {}
            }
        }

        assert!(
            saw_marker,
            "expected PowerShell output marker, got:\n{}",
            screen.dump_plain_text()
        );
        assert_eq!(exited_code, Some(0));
    }

    #[tokio::test]
    async fn closing_terminal_session_terminates_shell_and_grandchild_process() {
        let (session, mut rx) = TerminalSession::spawn(TerminalSpawnRequest {
            environment: Default::default(),
            command: "powershell.exe -NoLogo -NoProfile".to_string(),
            cwd: std::env::current_dir().ok(),
            size: TerminalSize::new(100, 24),
        })
        .expect("spawn PowerShell ConPTY");

        let shell_pid = session.pid();
        assert!(is_process_alive(shell_pid));

        let cmd = "$p = Start-Process -FilePath powershell.exe -ArgumentList '-NoLogo','-NoProfile','-Command','Start-Sleep -Seconds 60' -PassThru -WindowStyle Hidden; Write-Output ('CHILD_PID=' + $p.Id)\r";
        assert!(session.write(cmd.as_bytes().to_vec()));

        let mut screen = TerminalScreen::new(
            TerminalSize::new(100, 24),
            DEFAULT_TERMINAL_SCROLLBACK_LINES,
        );
        let mut child_pid: Option<u32> = None;
        let deadline = Instant::now() + Duration::from_secs(15);

        while Instant::now() < deadline && child_pid.is_none() {
            if let Ok(Some(TerminalEvent::Output(bytes))) =
                tokio::time::timeout(Duration::from_millis(200), rx.recv()).await
            {
                screen.process_bytes(&bytes);
                for reply in screen.take_pending_replies() {
                    let _ = session.write(reply);
                }
                for line in screen.dump_plain_text().lines() {
                    if let Some(rest) = line.trim().strip_prefix("CHILD_PID=")
                        && let Ok(pid) = rest.trim().parse::<u32>()
                    {
                        child_pid = Some(pid);
                        break;
                    }
                }
            }
        }

        let child_pid = child_pid.unwrap_or_else(|| {
            panic!(
                "failed to capture grandchild PID from ConPTY output:\n{}",
                screen.dump_plain_text()
            )
        });
        assert!(
            is_process_alive(child_pid),
            "grandchild should be alive before close"
        );

        // Closing/dropping the terminal session must terminate BOTH shell and grandchild via Job Object.
        session.terminate();
        drop(session);

        let kill_deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < kill_deadline {
            if !is_process_alive(shell_pid) && !is_process_alive(child_pid) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        assert!(
            !is_process_alive(shell_pid),
            "shell PID {shell_pid} still alive after terminal close"
        );
        assert!(
            !is_process_alive(child_pid),
            "grandchild PID {child_pid} escaped Job Object after terminal close"
        );
    }
}
