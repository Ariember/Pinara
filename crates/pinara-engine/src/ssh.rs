//! Stateless OpenSSH operations for POSIX hosts. Only the fixed bootstrap goes in argv.
use std::time::Duration;

use pinara_core::{DiskFingerprint, ProcessRequest, ShellChoice, TaskId, quote_shell_word};
use serde::Deserialize;
use serde_json::json;

use crate::process::{CancelToken, ProcessRunner};

const HELPER: &[u8] = include_bytes!("ssh_remote.py");
const MAX_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshHost {
    target: String,
    port: Option<u16>,
    #[cfg(test)]
    config: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Directory {
    pub path: String,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Deserialize)]
pub struct Entry {
    pub name: String,
    pub folder: bool,
}

fn valid_path(path: &str) -> bool {
    path.starts_with('/') && !path.chars().any(char::is_control)
}

impl SshHost {
    /// Accept a config alias or [user@]host[:port], never arbitrary ssh options.
    pub fn parse(address: &str) -> Result<Self, String> {
        let address = address.trim();
        let invalid = "SSH: [user@]host[:port]";
        let (target, port) = match address.split_once(':') {
            Some((target, port)) => (
                target,
                Some(port.parse::<u16>().ok().filter(|p| *p > 0).ok_or(invalid)?),
            ),
            None => (address, None),
        };
        let valid = |part: &str| {
            !part.is_empty()
                && !part.starts_with('-')
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        };
        let (user, host) = target
            .split_once('@')
            .map_or((None, target), |(u, h)| (Some(u), h));
        if !valid(host) || user.is_some_and(|u| !valid(u)) {
            return Err(invalid.into());
        }
        Ok(Self {
            target: target.into(),
            port,
            #[cfg(test)]
            config: None,
        })
    }

    pub fn address(&self) -> String {
        match self.port {
            Some(port) => format!("{}:{port}", self.target),
            None => self.target.clone(),
        }
    }

    fn args(&self) -> Vec<String> {
        let mut args = vec![
            "-oConnectTimeout=10".into(),
            "-oServerAliveInterval=15".into(),
            "-oServerAliveCountMax=2".into(),
            "-oClearAllForwardings=yes".into(),
        ];
        if let Some(port) = self.port {
            args.extend(["-p".into(), port.to_string()]);
        }
        #[cfg(test)]
        if let Some(config) = &self.config {
            args.extend(["-F".into(), config.clone()]);
        }
        args
    }

    pub fn terminal(&self, directory: Option<&str>) -> ShellChoice {
        let mut args = self.args();
        args.extend(["-tt".into(), self.target.clone()]);
        if let Some(path) = directory {
            // Keep arbitrary filenames out of both the ConPTY tokenizer and the remote shell.
            use std::fmt::Write as _;
            let mut hex = String::new();
            for byte in path.bytes() {
                write!(hex, "{byte:02x}").unwrap();
            }
            args.push(quote_shell_word(&format!(
                "exec python3 -I -c 'import os,sys;os.chdir(bytes.fromhex(sys.argv[1]));s=os.environ[sys.argv[2]];os.execl(s,s,sys.argv[3])' {hex} SHELL -i"
            )));
        }
        ShellChoice::new(
            format!("SSH {}", self.address()),
            format!("ssh {}", args.join(" ")),
        )
    }

    pub async fn list(&self, path: &str, cancel: CancelToken) -> Result<Directory, String> {
        let output = self.request("list", path, None, cancel).await?;
        let dir: Directory = serde_json::from_slice(&output).map_err(|e| format!("SSH: {e}"))?;
        if !valid_path(&dir.path)
            || dir.entries.len() > 4096
            || dir.entries.iter().any(|e| {
                matches!(e.name.as_str(), "" | "." | "..")
                    || e.name.contains(['/', '\\'])
                    || e.name.chars().any(char::is_control)
            })
        {
            return Err("SSH: unsupported directory entry".into());
        }
        Ok(dir)
    }

    pub async fn read(&self, path: &str, cancel: CancelToken) -> Result<Vec<u8>, String> {
        let output = self.request("read", path, None, cancel).await?;
        output
            .strip_prefix(b"file\n")
            .filter(|b| b.len() <= MAX_BYTES)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| "SSH: invalid file response".into())
    }

    pub async fn save(
        &self,
        path: &str,
        expected: &DiskFingerprint,
        bytes: &[u8],
        cancel: CancelToken,
    ) -> Result<DiskFingerprint, String> {
        let output = self
            .request("save", path, Some((expected, bytes)), cancel)
            .await?;
        if output != b"saved\n" {
            return Err("SSH: missing save confirmation".into());
        }
        Ok(DiskFingerprint::from_bytes(bytes))
    }

    async fn request(
        &self,
        op: &str,
        path: &str,
        upload: Option<(&DiskFingerprint, &[u8])>,
        cancel: CancelToken,
    ) -> Result<Vec<u8>, String> {
        let mut header = json!({"op":op,"path":path,"limit":MAX_BYTES});
        let mut input = HELPER.to_vec();
        if let Some((expected, bytes)) = upload {
            if bytes.len() > MAX_BYTES {
                return Err("SSH: file exceeds 2 MiB".into());
            }
            header["expected"] = json!(expected.sha256_hex);
            header["length"] = json!(bytes.len());
        }
        serde_json::to_writer(&mut input, &header).map_err(|e| e.to_string())?;
        input.push(b'\n');
        if let Some((_, bytes)) = upload {
            input.extend_from_slice(bytes);
        }
        let mut args = self.args();
        args.extend([
            "-T".into(),
            "-oBatchMode=yes".into(),
            "-oStrictHostKeyChecking=yes".into(),
            self.target.clone(),
            format!(
                "python3 -I -c 'import sys;exec(sys.stdin.buffer.read({}))'",
                HELPER.len()
            ),
        ]);
        let req = ProcessRequest::new(TaskId(0), "ssh", ".")
            .args(args)
            .timeout(Some(Duration::from_secs(30)));
        let result = ProcessRunner::new()
            .run_with_input(req, cancel, None, Some(input))
            .await;
        if !result.is_success() || result.stdout_truncated {
            let detail = result.stderr_lossy();
            return Err(format!(
                "SSH {:?}: {}",
                result.status,
                detail.trim().chars().take(512).collect::<String>()
            ));
        }
        Ok(result.stdout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinara_core::command_words;

    #[test]
    fn ssh_destination_and_terminal_arguments() {
        for input in [
            "",
            "-V",
            "user@-o",
            "user@@host",
            "a b",
            "a:0",
            "a:65536",
            "x;id",
            "host -F bad",
        ] {
            assert!(SshHost::parse(input).is_err(), "{input}");
        }
        let host = SshHost::parse("dev@board:2222").unwrap();
        let command = host.terminal(Some("/tmp/a 'x' $(exit)"));
        let words = command_words(&command.command);
        assert_eq!(
            &words[words.len() - 5..words.len() - 1],
            ["-p", "2222", "-tt", "dev@board"]
        );
        assert!(!command.command.contains("$(exit)"));
        assert!(
            SshHost::parse("board")
                .unwrap()
                .terminal(None)
                .command
                .ends_with("-tt board")
        );
    }

    #[tokio::test]
    #[cfg(windows)]
    #[ignore = "requires a disposable pinara-loopback OpenSSH fixture"]
    async fn ssh_conpty_runs_in_remote_folder() {
        use crate::terminal::{TerminalEvent, TerminalSession, TerminalSpawnRequest};
        use pinara_core::{TerminalScreen, TerminalSize};
        let mut host = SshHost::parse("pinara-loopback").unwrap();
        host.config = Some(std::env::var("PINARA_SSH_TEST_CONFIG").unwrap());
        let request = TerminalSpawnRequest {
            command: host.terminal(Some("/tmp")).command,
            environment: Default::default(),
            cwd: None,
            size: TerminalSize::DEFAULT,
        };
        let (session, mut events) = TerminalSession::spawn(request).unwrap();
        let mut screen = TerminalScreen::new(TerminalSize::DEFAULT, 100);
        let code =
            tokio::time::timeout(Duration::from_secs(15), async {
                let mut sent = false;
                loop {
                    match events.recv().await.unwrap() {
                        TerminalEvent::Output(bytes) => {
                            screen.process_bytes(&bytes);
                            for reply in screen.take_pending_replies() {
                                let _ = session.write(reply);
                            }
                            if !sent && !screen.dump_plain_text().trim().is_empty() {
                                assert!(session.write(
                                    b"test \"$(pwd)\" = /tmp && exit 43 || exit 44\r".to_vec()
                                ));
                                sent = true;
                            }
                        }
                        TerminalEvent::Exited(code) => break code,
                    }
                }
            })
            .await
            .unwrap();
        assert_eq!(code, 43);
    }

    #[tokio::test]
    #[ignore = "requires a disposable pinara-loopback OpenSSH fixture"]
    async fn ssh_loopback() {
        let mut host = SshHost::parse("pinara-loopback").unwrap();
        host.config = Some(std::env::var("PINARA_SSH_TEST_CONFIG").unwrap());
        let cancel = CancelToken::new();
        let dir = host.list("~", cancel.clone()).await.unwrap();
        assert!(
            dir.entries
                .iter()
                .any(|e| !e.folder && e.name == "test file.c")
        );
        let path = format!("{}/test file.c", dir.path);
        let original = host.read(&path, cancel.clone()).await.unwrap();
        let expected = DiskFingerprint::from_bytes(&original);
        let edited = "测试\r\n".repeat(32768);
        let updated = host
            .save(&path, &expected, edited.as_bytes(), cancel.clone())
            .await
            .unwrap();
        let conflict = host
            .save(&path, &expected, b"stale", cancel.clone())
            .await
            .unwrap_err();
        assert!(conflict.contains("Conflict"), "{conflict}");
        assert_eq!(
            host.read(&path, cancel.clone()).await.unwrap(),
            edited.as_bytes()
        );
        host.save(&path, &updated, &original, cancel.clone())
            .await
            .unwrap();
        cancel.cancel();
        assert!(
            host.list("~", cancel)
                .await
                .unwrap_err()
                .contains("Cancelled")
        );
    }
}
