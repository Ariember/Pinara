//! Stateless OpenSSH operations for POSIX hosts. Only the fixed bootstrap goes in argv.
use std::{sync::Arc, time::Duration};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

mod askpass;
pub use askpass::{HostKeyPrompt, askpass_exit_code};

use pinara_core::{DiskFingerprint, ProcessRequest, ShellChoice, TaskId, quote_shell_word};
use serde::Deserialize;
use serde_json::json;

use crate::process::{CancelToken, ProcessRunner};

const HELPER: &[u8] = include_bytes!("ssh_remote.py");
const MAX_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone)]
pub struct SshHost {
    target: String,
    port: Option<u16>,
    identity: Option<String>,
    secret: Option<Arc<Zeroizing<String>>>,
    #[cfg(test)]
    config: Option<String>,
}

// Reconnecting with new credentials must not create a second editor for the same file.
impl PartialEq for SshHost {
    fn eq(&self, other: &Self) -> bool {
        self.target == other.target && self.port == other.port
    }
}
impl Eq for SshHost {}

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
            Some((target, port)) => (target, Some(parse_port(port)?)),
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
            identity: None,
            secret: None,
            #[cfg(test)]
            config: None,
        })
    }

    pub fn configured(
        address: &str,
        port: &str,
        identity: &str,
        secret: String,
    ) -> Result<Self, String> {
        let mut host = Self::parse(address)?;
        if !port.trim().is_empty() {
            let port = parse_port(port.trim())?;
            if host.port.is_some_and(|p| p != port) {
                return Err(pinara_core::tr!("workbench.window.ssh_conflict").into());
            }
            host.port = Some(port);
        }
        let identity = identity.trim();
        if !identity.is_empty() {
            if identity.contains('"')
                || identity.chars().any(char::is_control)
                || identity.to_ascii_lowercase().ends_with(".pub")
            {
                return Err(pinara_core::tr!("workbench.window.ssh_invalid_key").into());
            }
            host.identity = Some(identity.into());
        }
        if !secret.is_empty() {
            if secret.contains(['\0', '\r', '\n']) {
                return Err(pinara_core::tr!("workbench.window.ssh_invalid_password").into());
            }
            host.secret = Some(Arc::new(Zeroizing::new(secret)));
        }
        Ok(host)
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
        if let Some(identity) = &self.identity {
            args.extend(["-oIdentitiesOnly=yes".into(), "-i".into(), identity.clone()]);
        }
        #[cfg(test)]
        if let Some(config) = &self.config {
            args.extend(["-F".into(), config.clone()]);
        }
        args
    }

    pub fn terminal(&self, directory: Option<&str>) -> ShellChoice {
        let mut args: Vec<_> = self.args().iter().map(|a| quote_shell_word(a)).collect();
        if directory.is_some() && self.secret.is_some() {
            args.extend([
                "-oBatchMode=no".into(),
                "-oStrictHostKeyChecking=yes".into(),
                "-oNumberOfPasswordPrompts=1".into(),
                self.authentication().into(),
            ]);
        }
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

    fn authentication(&self) -> &'static str {
        if self.identity.is_none() && self.secret.is_some() {
            "-oPreferredAuthentications=password"
        } else {
            "-oPreferredAuthentications=publickey"
        }
    }

    pub async fn list(&self, path: &str, cancel: CancelToken) -> Result<Directory, String> {
        self.list_inner(path, cancel, None).await
    }

    pub async fn connect(
        &self,
        path: &str,
        cancel: CancelToken,
        confirm: oneshot::Sender<HostKeyPrompt>,
    ) -> Result<Directory, String> {
        self.list_inner(path, cancel, Some(confirm)).await
    }

    async fn list_inner(
        &self,
        path: &str,
        cancel: CancelToken,
        confirm: Option<oneshot::Sender<HostKeyPrompt>>,
    ) -> Result<Directory, String> {
        let output = self.request("list", path, None, cancel, confirm).await?;
        let dir: Directory = serde_json::from_slice(&output).map_err(|e| format!("SSH: {e}"))?;
        if !valid_path(&dir.path)
            || dir.entries.len() > 4096
            || dir.entries.iter().any(|e| {
                matches!(e.name.as_str(), "" | "." | "..")
                    || e.name.contains(['/', '\\'])
                    || e.name.chars().any(char::is_control)
            })
        {
            return Err(pinara_core::tr!("engine.io.ssh_invalid_entry").into());
        }
        Ok(dir)
    }

    pub async fn read(&self, path: &str, cancel: CancelToken) -> Result<Vec<u8>, String> {
        let output = self.request("read", path, None, cancel, None).await?;
        output
            .strip_prefix(b"file\n")
            .filter(|b| b.len() <= MAX_BYTES)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| pinara_core::tr!("engine.io.ssh_invalid_file").into())
    }

    pub async fn save(
        &self,
        path: &str,
        expected: &DiskFingerprint,
        bytes: &[u8],
        cancel: CancelToken,
    ) -> Result<DiskFingerprint, String> {
        let output = self
            .request("save", path, Some((expected, bytes)), cancel, None)
            .await?;
        if output != b"saved\n" {
            return Err(pinara_core::tr!("engine.io.ssh_save_unconfirmed").into());
        }
        Ok(DiskFingerprint::from_bytes(bytes))
    }

    async fn request(
        &self,
        op: &str,
        path: &str,
        upload: Option<(&DiskFingerprint, &[u8])>,
        cancel: CancelToken,
        confirm: Option<oneshot::Sender<HostKeyPrompt>>,
    ) -> Result<Vec<u8>, String> {
        let mut header = json!({"op":op,"path":path,"limit":MAX_BYTES});
        let mut input = HELPER.to_vec();
        if let Some((expected, bytes)) = upload {
            if bytes.len() > MAX_BYTES {
                return Err(pinara_core::tr!("engine.io.ssh_size_limit").into());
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
        let interactive = confirm.is_some() || self.secret.is_some();
        args.push(
            if interactive {
                "-oBatchMode=no"
            } else {
                "-oBatchMode=yes"
            }
            .into(),
        );
        args.push(
            if confirm.is_some() {
                "-oStrictHostKeyChecking=ask"
            } else {
                "-oStrictHostKeyChecking=yes"
            }
            .into(),
        );
        if interactive {
            args.push(self.authentication().into());
        }
        args.extend([
            "-T".into(),
            "-oNumberOfPasswordPrompts=1".into(),
            self.target.clone(),
            format!(
                "python3 -I -c 'import sys;exec(sys.stdin.buffer.read({}))'",
                HELPER.len()
            ),
        ]);
        let mut req = ProcessRequest::new(TaskId(0), "ssh", ".")
            .args(args)
            .timeout(Some(Duration::from_secs(if confirm.is_some() {
                90
            } else {
                30
            })));
        let runner = ProcessRunner::new();
        let result = if interactive {
            let (broker, environment) =
                askpass::Broker::prepare().map_err(|e| format!("SSH askpass: {e}"))?;
            req.environment_overrides
                .extend(environment.map(|(k, v)| (k.into(), v.into())));
            tokio::select! {
                result = runner.run_with_input(req, cancel, None, Some(input)) => result,
                Err(err) = broker.serve(self, confirm) => return Err(format!("SSH askpass: {err}")),
            }
        } else {
            runner.run_with_input(req, cancel, None, Some(input)).await
        };
        if !result.is_success() || result.stdout_truncated {
            let stderr = result.stderr_lossy();
            let detail = ssh_error_detail(stderr.trim());
            return Err(format!(
                "SSH {}: {}",
                result.status.label(),
                detail.chars().take(512).collect::<String>()
            ));
        }
        Ok(result.stdout)
    }
}

// Only the bundled helper's final line is a code. Keep OpenSSH diagnostics verbatim.
fn ssh_error_detail(stderr: &str) -> String {
    let (prefix, code) = stderr.split_at(stderr.rfind('\n').map_or(0, |i| i + 1));
    let message = match code {
        "pinara-ssh:regular_only" => pinara_core::tr!("engine.io.ssh_regular_only"),
        "pinara-ssh:size_limit" => pinara_core::tr!("engine.io.ssh_size_limit"),
        "pinara-ssh:invalid_upload" => pinara_core::tr!("engine.io.ssh_invalid_upload"),
        "pinara-ssh:not_writable" => pinara_core::tr!("engine.io.ssh_not_writable"),
        "pinara-ssh:file_changed" => pinara_core::tr!("engine.io.ssh_file_changed"),
        "pinara-ssh:too_many_entries" => pinara_core::tr!("engine.io.ssh_too_many_entries"),
        "pinara-ssh:unknown_operation" => pinara_core::tr!("engine.io.ssh_unknown_operation"),
        _ => return stderr.to_owned(),
    };
    format!("{prefix}{message}")
}

fn parse_port(port: &str) -> Result<u16, String> {
    port.parse()
        .ok()
        .filter(|p| *p > 0 && port.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| pinara_core::tr!("workbench.window.ssh_invalid_port").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinara_core::command_words;

    #[test]
    fn ssh_helper_messages_preserve_external_diagnostics() {
        assert_eq!(
            ssh_error_detail("notice\r\npinara-ssh:file_changed"),
            format!(
                "notice\r\n{}",
                pinara_core::tr!("engine.io.ssh_file_changed")
            )
        );
        assert_eq!(ssh_error_detail("Permission denied"), "Permission denied");
        assert_eq!(ssh_error_detail("pinara-ssh:unknown"), "pinara-ssh:unknown");
    }

    #[test]
    fn ssh_form_validates_ports_and_keeps_credentials_out_of_commands() {
        for port in ["0", "65536", "-1", "+22", "abc", "22 -v"] {
            assert!(SshHost::configured("dev", port, "", String::new()).is_err());
        }
        assert!(SshHost::configured("dev:2222", "22", "", String::new()).is_err());
        assert!(SshHost::configured("dev", "", "id.pub", String::new()).is_err());
        assert!(SshHost::configured("dev", "", "", "x\ny".into()).is_err());
        let key = r"C:\ssh keys\id_ed25519";
        let host = SshHost::configured("user@dev", "2222", key, "private value".into()).unwrap();
        assert_eq!(host.address(), "user@dev:2222");
        let words = command_words(&host.terminal(None).command);
        assert!(words.windows(2).any(|pair| pair == ["-i", key]));
        assert!(!words.join(" ").contains("private value"));
        assert!(
            !SshHost::configured("alias", "", "", String::new())
                .unwrap()
                .args()
                .contains(&"-p".to_string())
        );
    }

    #[tokio::test]
    #[ignore = "requires the disposable loopback fixture and a built Pinara askpass executable"]
    async fn ssh_askpass_loopback() {
        let config = std::env::var("PINARA_SSH_TEST_CONFIG").unwrap();
        let key = std::env::var("PINARA_SSH_TEST_KEY").unwrap();
        let mut host =
            SshHost::configured("pinara-loopback", "", "", "fixture password".into()).unwrap();
        host.config = Some(config.clone());
        let cancel = CancelToken::new();
        let (tx, rx) = oneshot::channel::<HostKeyPrompt>();
        let reject = async {
            rx.await.unwrap().answer.send(false).unwrap();
        };
        let (result, ()) = tokio::join!(host.connect("~", cancel.clone(), tx), reject);
        assert!(result.is_err());
        let (tx, rx) = oneshot::channel();
        let approve = async {
            if let Ok(HostKeyPrompt { message, answer }) = rx.await {
                assert!(message.contains("SHA256:"));
                answer.send(true).unwrap();
                true
            } else {
                false
            }
        };
        let (result, prompted) = tokio::join!(host.connect("~", cancel.clone(), tx), approve);
        assert_eq!(result.unwrap().path, "/fixture");
        assert!(prompted);
        let mut automatic = SshHost::parse("pinara-auto").unwrap();
        automatic.config = Some(config.clone());
        let (tx, rx) = oneshot::channel();
        drop(rx);
        assert_eq!(
            automatic
                .connect("~", cancel.clone(), tx)
                .await
                .unwrap()
                .path,
            "/fixture"
        );
        assert_eq!(
            host.list("~", cancel.clone()).await.unwrap().path,
            "/fixture"
        );
        let mut encrypted =
            SshHost::configured("pinara-loopback", "", &key, "fixture passphrase".into()).unwrap();
        encrypted.config = Some(config);
        assert_eq!(encrypted.list("~", cancel).await.unwrap().path, "/fixture");

        #[cfg(windows)]
        {
            use crate::terminal::{TerminalEvent, TerminalSession, TerminalSpawnRequest};
            use pinara_core::{TerminalScreen, TerminalSize};
            let mut request = TerminalSpawnRequest {
                command: host.terminal(Some("/fixture")).command,
                environment: Default::default(),
                cwd: None,
                size: TerminalSize::DEFAULT,
            };
            let _login = host.prepare_terminal_login(&mut request).unwrap();
            assert!(
                !request
                    .environment
                    .values()
                    .any(|v| v.contains("fixture password"))
            );
            let (session, mut events) = TerminalSession::spawn(request).unwrap();
            let mut screen = TerminalScreen::new(TerminalSize::DEFAULT, 100);
            let code = tokio::time::timeout(Duration::from_secs(15), async {
                loop {
                    match events.recv().await.unwrap() {
                        TerminalEvent::Output(bytes) => {
                            screen.process_bytes(&bytes);
                            for reply in screen.take_pending_replies() {
                                let _ = session.write(reply);
                            }
                        }
                        TerminalEvent::Exited(code) => break code,
                    }
                }
            })
            .await
            .unwrap();
            assert_eq!(code, 43, "{}", screen.dump_plain_text());
        }
    }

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
        assert!(
            conflict.contains(pinara_core::tr!("engine.io.ssh_file_changed")),
            "{conflict}"
        );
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
                .contains(pinara_core::tr!("core.misc.process_cancelled"))
        );
    }
}
