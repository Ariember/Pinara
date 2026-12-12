//! One command table and stdout decoder belong to one GDB process.
mod protocol;

pub use protocol::{
    AsyncKind, MiDecoder, MiField, MiParseError, MiRecord, MiResult, MiValue, StreamKind,
    parse_record,
};

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;
use std::time::Instant;
use tokio::sync::oneshot;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MiCommandError {
    InvalidCommand,
    TokensExhausted,
    TimedOut,
    Cancelled,
    Disconnected,
    Exited,
}

impl std::fmt::Display for MiCommandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "GDB/MI command: {self:?}")
    }
}
impl std::error::Error for MiCommandError {}

pub struct MiCommand {
    pub token: String,
    /// Complete stdin record, including LF. Use a single writer for the session.
    pub line: String,
    response: oneshot::Receiver<Result<MiResult, MiCommandError>>,
}

impl MiCommand {
    /// Returns the result class and fields, including GDB's structured ^error.
    pub async fn response(self) -> Result<MiResult, MiCommandError> {
        self.response
            .await
            .unwrap_or(Err(MiCommandError::Disconnected))
    }
}

pub struct MiByteCommand {
    pub token: String,
    /// Complete stdin record bytes (supporting Windows `CP_ACP` host filesystem paths), including LF.
    pub line: Vec<u8>,
    response: oneshot::Receiver<Result<MiResult, MiCommandError>>,
}

impl MiByteCommand {
    /// Returns the result class and fields, including GDB's structured ^error.
    pub async fn response(self) -> Result<MiResult, MiCommandError> {
        self.response
            .await
            .unwrap_or(Err(MiCommandError::Disconnected))
    }
}

struct Pending {
    deadline: Instant,
    sender: oneshot::Sender<Result<MiResult, MiCommandError>>,
}

#[derive(Default)]
pub struct MiCommands {
    last_token: u64,
    pending: BTreeMap<String, Pending>,
    closed: Option<MiCommandError>,
}

impl MiCommands {
    /// Register before writing stdin so an immediate result can be matched.
    pub fn issue(
        &mut self,
        operation: &str,
        args: &[&str],
        deadline: Instant,
    ) -> Result<MiCommand, MiCommandError> {
        if let Some(reason) = self.closed {
            return Err(reason);
        }
        if !operation.strip_prefix('-').is_some_and(|name| {
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        }) || args.iter().any(|arg| arg.contains('\0'))
        {
            return Err(MiCommandError::InvalidCommand);
        }
        self.last_token = self
            .last_token
            .checked_add(1)
            .ok_or(MiCommandError::TokensExhausted)?;
        let token = self.last_token.to_string();
        let mut line = format!("{token}{operation}");
        for arg in args {
            line.push(' ');
            push_argument(&mut line, arg);
        }
        line.push('\n');
        let (sender, response) = oneshot::channel();
        self.pending
            .insert(token.clone(), Pending { deadline, sender });
        Ok(MiCommand {
            token,
            line,
            response,
        })
    }

    /// Byte-preserving variant of `issue` for host filesystem paths encoded in Windows `CP_ACP`
    /// when `arm-none-eabi-gdb.exe` cannot open raw UTF-8 narrow strings via Win32 `*A` APIs.
    pub fn issue_bytes(
        &mut self,
        operation: &str,
        args: &[&[u8]],
        deadline: Instant,
    ) -> Result<MiByteCommand, MiCommandError> {
        if let Some(reason) = self.closed {
            return Err(reason);
        }
        if !operation.strip_prefix('-').is_some_and(|name| {
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        }) || args.iter().any(|arg| arg.contains(&0))
        {
            return Err(MiCommandError::InvalidCommand);
        }
        self.last_token = self
            .last_token
            .checked_add(1)
            .ok_or(MiCommandError::TokensExhausted)?;
        let token = self.last_token.to_string();
        let mut line = Vec::with_capacity(token.len() + operation.len() + 32);
        line.extend_from_slice(token.as_bytes());
        line.extend_from_slice(operation.as_bytes());
        for arg in args {
            line.push(b' ');
            push_argument_bytes(&mut line, arg);
        }
        line.push(b'\n');
        let (sender, response) = oneshot::channel();
        self.pending
            .insert(token.clone(), Pending { deadline, sender });
        Ok(MiByteCommand {
            token,
            line,
            response,
        })
    }

    /// Forward async, stream, prompt and unmatched result records unchanged to the caller.
    /// A result never changes target run state. Only the matching waiter consumes it.
    pub fn route(&mut self, record: MiRecord, now: Instant) -> Option<MiRecord> {
        let MiRecord::Result { token, result } = record else {
            return Some(record);
        };
        if let Some(waiter) = token.as_ref().and_then(|key| self.pending.remove(key)) {
            if now < waiter.deadline {
                let _ = waiter.sender.send(Ok(result));
                return None;
            }
            let _ = waiter.sender.send(Err(MiCommandError::TimedOut));
        }
        Some(MiRecord::Result { token, result })
    }

    /// Call on the transport timer, including when stdout is idle.
    pub fn expire(&mut self, now: Instant) {
        for (_, entry) in self
            .pending
            .extract_if(.., |_, entry| entry.deadline <= now)
        {
            let _ = entry.sender.send(Err(MiCommandError::TimedOut));
        }
    }

    /// Cancel the local wait. Interrupting execution on the board is a separate MI operation.
    pub fn cancel(&mut self, token: &str) {
        if let Some(entry) = self.pending.remove(token) {
            let _ = entry.sender.send(Err(MiCommandError::Cancelled));
        }
    }

    pub fn disconnected(&mut self) {
        self.close(MiCommandError::Disconnected);
    }
    pub fn process_exited(&mut self) {
        self.close(MiCommandError::Exited);
    }

    fn close(&mut self, reason: MiCommandError) {
        self.closed.get_or_insert(reason);
        for (_, entry) in std::mem::take(&mut self.pending) {
            let _ = entry.sender.send(Err(reason));
        }
    }
}

fn push_argument(out: &mut String, arg: &str) {
    if !arg.is_empty()
        && arg
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\\'))
    {
        out.push_str(arg);
        return;
    }
    out.push('"');
    for c in arg.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c.is_ascii_control() => write!(out, "\\{:03o}", c as u8).expect("String write"),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Formats a host filesystem path for GDB/MI3 commands (`-file-exec-and-symbols`, `--source`),
/// relativizing against `gdb_cwd` first (producing pure ASCII for content-addressed `<sha256>.elf`
/// snapshots even under Chinese/space Windows usernames) and encoding any remaining non-ASCII
/// characters into the host narrow code page (`CP_ACP` on Windows).
pub fn encode_mi_host_path_arg(path: &Path, gdb_cwd: Option<&Path>) -> Vec<u8> {
    let norm = pinara_core::normalize_openocd_path_in_dir(path, gdb_cwd).unwrap_or_else(|_| {
        pinara_core::strip_windows_verbatim_prefix(path)
            .to_string_lossy()
            .replace('\\', "/")
    });
    if norm.is_ascii() {
        return norm.into_bytes();
    }
    crate::platform::encode_host_ansi(&norm).unwrap_or_else(|| norm.into_bytes())
}

fn push_argument_bytes(out: &mut Vec<u8>, arg: &[u8]) {
    if !arg.is_empty()
        && arg
            .iter()
            .all(|&b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\\'))
    {
        out.extend_from_slice(arg);
        return;
    }
    out.push(b'"');
    for &b in arg {
        match b {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\t' => out.extend_from_slice(b"\\t"),
            b if b.is_ascii_control() => {
                let _ = write!(out, "\\{:03o}", b);
            }
            b => out.push(b),
        }
    }
    out.push(b'"');
}
