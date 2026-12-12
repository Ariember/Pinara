//! OpenSSH starts the same executable in askpass mode. The environment only carries
//! a per-process rendezvous token. The listener lives exactly as long as the request.
use super::*;
use std::{
    env,
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpStream},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

const ENDPOINT: &str = "PINARA_SSH_ASKPASS";
const LIMIT: usize = 8192;

pub struct HostKeyPrompt {
    pub message: String,
    pub answer: oneshot::Sender<bool>,
}

pub fn askpass_exit_code() -> Option<i32> {
    let endpoint = env::var(ENDPOINT).ok()?;
    Some(if ask(&endpoint).is_ok() { 0 } else { 1 })
}

fn ask(endpoint: &str) -> io::Result<()> {
    // ProxyJump starts another ssh that inherits SSH_ASKPASS. Never answer a
    // jump host's prompts with the destination's password.
    let (launcher, endpoint) = endpoint
        .split_once(':')
        .ok_or(io::ErrorKind::InvalidInput)?;
    if !direct_request(launcher.parse().map_err(|_| io::ErrorKind::InvalidInput)?) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let (port, token) = endpoint
        .split_once(':')
        .ok_or(io::ErrorKind::InvalidInput)?;
    let port = port.parse().map_err(|_| io::ErrorKind::InvalidInput)?;
    let prompt = env::args_os().nth(1).ok_or(io::ErrorKind::InvalidInput)?;
    let prompt = prompt.to_string_lossy();
    if prompt.len() > LIMIT || token.len() != 32 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut stream = TcpStream::connect_timeout(
        &SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into(),
        Duration::from_secs(3),
    )?;
    stream.set_read_timeout(Some(Duration::from_secs(90)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    stream.write_all(token.as_bytes())?;
    stream.write_all(&(prompt.len() as u16).to_be_bytes())?;
    stream.write_all(prompt.as_bytes())?;
    let mut response = Zeroizing::new(Vec::new());
    stream.take(LIMIT as u64 + 1).read_to_end(&mut response)?;
    if response.is_empty() || response.len() > LIMIT {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut out = io::stdout().lock();
    out.write_all(&response)?;
    out.write_all(b"\n")?;
    out.flush()
}

#[cfg(windows)]
fn direct_request(launcher: u32) -> bool {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
    };
    // SAFETY: the process snapshot is owned here, and each call receives a
    // writable entry with the size required by ToolHelp.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return false;
        }
        let _handle = OwnedHandle::from_raw_handle(snapshot);
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of_val(&entry) as u32;
        let parent = |pid: u32, entry: &mut PROCESSENTRY32W| {
            let mut ok = Process32FirstW(snapshot, entry);
            while ok != 0 {
                if entry.th32ProcessID == pid {
                    return Some(entry.th32ParentProcessID);
                }
                ok = Process32NextW(snapshot, entry);
            }
            None
        };
        parent(std::process::id(), &mut entry).and_then(|pid| parent(pid, &mut entry))
            == Some(launcher)
    }
}

#[cfg(not(windows))]
fn direct_request(launcher: u32) -> bool {
    fn parent(pid: u32) -> Option<u32> {
        std::fs::read_to_string(format!("/proc/{pid}/status"))
            .ok()?
            .lines()
            .find_map(|line| line.strip_prefix("PPid:")?.trim().parse().ok())
    }
    parent(std::process::id()).and_then(parent) == Some(launcher)
}

pub(super) struct Broker {
    listener: TcpListener,
    token: String,
}

impl Broker {
    pub fn prepare() -> io::Result<(Self, [(String, String); 3])> {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let listener = TcpListener::from_std(listener)?;
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
        let token = format!("{:032x}", u128::from_ne_bytes(bytes));
        let port = listener.local_addr()?.port();
        let helper = env::current_exe()?;
        #[cfg(test)]
        let helper = env::var_os("PINARA_SSH_TEST_HELPER")
            .map(std::path::PathBuf::from)
            .unwrap_or(helper);
        let environment = [
            (
                "SSH_ASKPASS".into(),
                helper
                    .into_os_string()
                    .into_string()
                    .map_err(|_| io::ErrorKind::InvalidData)?,
            ),
            ("SSH_ASKPASS_REQUIRE".into(), "force".into()),
            (
                ENDPOINT.into(),
                format!("{}:{port}:{token}", std::process::id()).into(),
            ),
        ];
        Ok((Self { listener, token }, environment))
    }

    pub async fn serve(
        self,
        host: &SshHost,
        mut confirm: Option<oneshot::Sender<HostKeyPrompt>>,
    ) -> io::Result<()> {
        loop {
            let (mut stream, _) = self.listener.accept().await?;
            let Ok(Ok(prompt)) =
                tokio::time::timeout(Duration::from_secs(2), self.read_prompt(&mut stream)).await
            else {
                continue;
            };
            if prompt.starts_with("The authenticity of host ") && prompt.contains("fingerprint") {
                let (answer, rx) = oneshot::channel();
                if let Some(tx) = confirm.take()
                    && tx
                        .send(HostKeyPrompt {
                            message: prompt,
                            answer,
                        })
                        .is_ok()
                    && rx.await == Ok(true)
                {
                    let _ = stream.write_all(b"yes").await;
                }
            } else if matches_secret(&prompt, host.identity.is_some())
                && let Some(value) = &host.secret
            {
                return stream.write_all(value.as_bytes()).await;
            }
        }
    }

    async fn read_prompt(&self, stream: &mut tokio::net::TcpStream) -> io::Result<String> {
        let mut token = [0; 32];
        stream.read_exact(&mut token).await?;
        if token != self.token.as_bytes() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let len = stream.read_u16().await? as usize;
        if len > LIMIT {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut prompt = vec![0; len];
        stream.read_exact(&mut prompt).await?;
        String::from_utf8(prompt).map_err(|_| io::ErrorKind::InvalidData.into())
    }
}

/// The terminal pump owns this guard and drops it on close, restart or failed spawn.
pub struct TerminalLogin(tokio::task::JoinHandle<()>);

impl Drop for TerminalLogin {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl SshHost {
    /// Called on the terminal's blocking spawn worker, inside the engine runtime.
    pub fn prepare_terminal_login(
        self,
        request: &mut crate::terminal::TerminalSpawnRequest,
    ) -> Result<Option<TerminalLogin>, pinara_core::PinaraError> {
        if self.secret.is_none() {
            return Ok(None);
        }
        let (broker, environment) = Broker::prepare()
            .map_err(|e| pinara_core::PinaraError::InvalidState(format!("SSH askpass: {e}")))?;
        Arc::make_mut(&mut request.environment).extend(environment);
        Ok(Some(TerminalLogin(tokio::spawn(async move {
            let _ = tokio::time::timeout(Duration::from_secs(30), broker.serve(&self, None)).await;
        }))))
    }
}

fn matches_secret(prompt: &str, key: bool) -> bool {
    if key {
        prompt.starts_with("Enter passphrase for key ") && prompt.trim_end().ends_with(':')
    } else {
        prompt.trim_end().ends_with("'s password:")
    }
}
