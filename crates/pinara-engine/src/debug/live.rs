use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use pinara_core::{
    TaskId, elf_has_static_object_covering, escape_openocd_tcl_string, find_elf_symbol,
};
use tokio::io::{self, BufReader};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout};

use super::{
    DebugEvent,
    control::field_text,
    inspection::validate_readonly_expression,
    transport::{DebugProcesses, Gdb},
};
use crate::persistence::{
    DEFAULT_LIVE_WATCH_INTERVAL_MS, MAX_LIVE_WATCH_INTERVAL_MS, MIN_LIVE_WATCH_INTERVAL_MS,
    current_unix_ms,
};

const TCL_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const TCL_RPC_TIMEOUT: Duration = Duration::from_millis(1_500);
const MAX_TCL_REPLY_BYTES: usize = 256 * 1024;
pub const MAX_LIVE_WATCH_ITEMS: usize = 16;
pub const MAX_LIVE_WATCH_ITEM_BYTES: usize = 32;

/// Scalar / buffer decoding rule for non-halting Live Watch memory reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveWatchValueKind {
    Bool,
    Unsigned(usize),
    Signed(usize),
    Pointer32,
    Float32,
    Float64,
    Bytes(usize),
}

impl LiveWatchValueKind {
    pub const fn byte_len(self) -> usize {
        match self {
            Self::Bool => 1,
            Self::Unsigned(n) | Self::Signed(n) | Self::Bytes(n) => n,
            Self::Pointer32 | Self::Float32 => 4,
            Self::Float64 => 8,
        }
    }

    pub fn from_c_type_and_size(c_type: Option<&str>, raw_size: usize) -> Self {
        let clamped = raw_size.clamp(1, MAX_LIVE_WATCH_ITEM_BYTES);
        let Some(ty) = c_type else {
            return match raw_size {
                1 => Self::Unsigned(1),
                2 => Self::Unsigned(2),
                4 => Self::Unsigned(4),
                8 => Self::Unsigned(8),
                _ => Self::Bytes(clamped),
            };
        };
        let mut clean = ty.trim().to_ascii_lowercase();
        for qual in ["volatile ", "const ", "restrict "] {
            clean = clean.replace(qual, "");
        }
        let clean = clean.trim();

        if clean.contains('[') || clean.starts_with("struct ") || clean.starts_with("union ") {
            return Self::Bytes(clamped);
        }
        if clean.ends_with('*') {
            return if raw_size == 8 {
                Self::Unsigned(8)
            } else {
                Self::Pointer32
            };
        }
        if matches!(clean, "bool" | "_bool") {
            return Self::Bool;
        }
        if clean == "float" || (clean == "double" && raw_size == 4) {
            return Self::Float32;
        }
        if clean == "double" && raw_size == 8 {
            return Self::Float64;
        }
        let is_unsigned = clean.starts_with('u')
            || clean.contains("unsigned")
            || matches!(clean, "size_t" | "uintptr_t" | "char");
        match raw_size {
            1 => {
                if is_unsigned && !clean.contains("signed char") {
                    Self::Unsigned(1)
                } else {
                    Self::Signed(1)
                }
            }
            2 => {
                if is_unsigned {
                    Self::Unsigned(2)
                } else {
                    Self::Signed(2)
                }
            }
            4 => {
                if is_unsigned {
                    Self::Unsigned(4)
                } else {
                    Self::Signed(4)
                }
            }
            8 => {
                if is_unsigned {
                    Self::Unsigned(8)
                } else {
                    Self::Signed(8)
                }
            }
            _ => Self::Bytes(clamped),
        }
    }

    pub fn format_le_bytes(self, bytes: &[u8]) -> Option<String> {
        if bytes.len() < self.byte_len() {
            return None;
        }
        Some(match self {
            Self::Bool => {
                if bytes[0] == 0 {
                    "false (0)".to_owned()
                } else {
                    format!("true ({})", bytes[0])
                }
            }
            Self::Pointer32 => {
                let v = u32::from_le_bytes(bytes[..4].try_into().ok()?);
                format!("0x{v:08X}")
            }
            Self::Unsigned(1) => format!("{} (0x{:02X})", bytes[0], bytes[0]),
            Self::Unsigned(2) => {
                let v = u16::from_le_bytes(bytes[..2].try_into().ok()?);
                format!("{v} (0x{v:04X})")
            }
            Self::Unsigned(4) => {
                let v = u32::from_le_bytes(bytes[..4].try_into().ok()?);
                format!("{v} (0x{v:08X})")
            }
            Self::Unsigned(8) => {
                let v = u64::from_le_bytes(bytes[..8].try_into().ok()?);
                format!("{v} (0x{v:016X})")
            }
            Self::Signed(1) => {
                let v = bytes[0] as i8;
                format!("{v} (0x{:02X})", bytes[0])
            }
            Self::Signed(2) => {
                let u = u16::from_le_bytes(bytes[..2].try_into().ok()?);
                format!("{} (0x{u:04X})", u as i16)
            }
            Self::Signed(4) => {
                let u = u32::from_le_bytes(bytes[..4].try_into().ok()?);
                format!("{} (0x{u:08X})", u as i32)
            }
            Self::Signed(8) => {
                let u = u64::from_le_bytes(bytes[..8].try_into().ok()?);
                format!("{} (0x{u:016X})", u as i64)
            }
            Self::Float32 => {
                let v = f32::from_le_bytes(bytes[..4].try_into().ok()?);
                format!("{v:.6}")
            }
            Self::Float64 => {
                let v = f64::from_le_bytes(bytes[..8].try_into().ok()?);
                format!("{v:.8}")
            }
            Self::Unsigned(_) | Self::Signed(_) | Self::Bytes(_) => {
                let mut hex = String::with_capacity(bytes.len() * 3 + 2);
                hex.push('[');
                for (i, b) in bytes.iter().take(self.byte_len()).enumerate() {
                    if i > 0 {
                        hex.push(' ');
                    }
                    use std::fmt::Write as _;
                    let _ = write!(hex, "{b:02X}");
                }
                hex.push(']');
                hex
            }
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveWatchResolvedTarget {
    pub expression: String,
    pub address: u64,
    pub byte_size: usize,
    pub kind: LiveWatchValueKind,
    pub type_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveWatchSample {
    pub expression: String,
    pub address: Option<u64>,
    pub type_name: Option<String>,
    pub value: Result<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RttSessionConfig {
    pub address: u64,
    pub size: u32,
    pub control_block_id: String,
    pub channel: u32,
    pub polling_interval_ms: u32,
    pub prefer_elf_symbol: bool,
}

impl Default for RttSessionConfig {
    fn default() -> Self {
        Self {
            address: 0x2000_0000,
            size: 0x5000,
            control_block_id: "SEGGER RTT".to_owned(),
            channel: 0,
            polling_interval_ms: 25,
            prefer_elf_symbol: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RttStatus {
    Stopped,
    Starting,
    Running {
        address: u64,
        size: u32,
        channel: u32,
        tcp_port: u16,
        channels_info: String,
    },
    Failed(String),
}

/// Machine-to-machine client for OpenOCD's `\x1a`-framed `tcl port` RPC interface.
///
/// Uses `std::net::TcpStream` inside `tokio::task::spawn_blocking` so we never block the async
/// executor or GPUI thread and require zero extra `tokio` features in `Cargo.toml`.
pub struct OpenOcdTclClient {
    addr: SocketAddr,
    stream: Option<TcpStream>,
    next_seq: u64,
}

impl OpenOcdTclClient {
    pub async fn connect(addr: SocketAddr) -> Result<Self, String> {
        let stream = tokio::task::spawn_blocking(move || connect_std_tcp(addr))
            .await
            .map_err(|e| e.to_string())??;
        Ok(Self {
            addr,
            stream: Some(stream),
            next_seq: 1,
        })
    }

    pub async fn eval(&mut self, tcl_command: &str) -> Result<String, String> {
        if tcl_command.contains('\0') || tcl_command.contains('\x1a') {
            return Err("invalid control character in OpenOCD Tcl command".to_owned());
        }
        let Some(mut stream) = self.stream.take() else {
            return Err(format!("OpenOCD Tcl RPC {} is closed", self.addr));
        };
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        let wrapped = format!(
            "if {{[catch {{{tcl_command}}} pinara_tcl_res]}} {{ format \"PINARA_ERR#{seq}:%s\" $pinara_tcl_res }} else {{ format \"PINARA_OK#{seq}:%s\" $pinara_tcl_res }}\x1a"
        );
        let (returned_stream, transport_outcome) = tokio::task::spawn_blocking(move || {
            let res = eval_sync(&mut stream, wrapped.as_bytes(), seq);
            (stream, res)
        })
        .await
        .map_err(|e| e.to_string())?;
        match transport_outcome {
            Ok(cmd_result) => {
                // Framed Tcl reply arrived intact (even if the Tcl command itself returned ERR),
                // so the TCP stream remains healthy and synchronized at the `\x1a` boundary.
                self.stream = Some(returned_stream);
                cmd_result
            }
            Err(io_err) => Err(io_err),
        }
    }

    /// Reads `byte_len` bytes from `address` via OpenOCD's background AHB-AP `read_memory`.
    pub async fn read_memory_bytes(
        &mut self,
        address: u64,
        byte_len: usize,
    ) -> Result<Vec<u8>, String> {
        let len = byte_len.clamp(1, MAX_LIVE_WATCH_ITEM_BYTES);
        let (width_bits, count) = if address.is_multiple_of(4) && len.is_multiple_of(4) {
            (32u32, len / 4)
        } else if address.is_multiple_of(2) && len.is_multiple_of(2) {
            (16u32, len / 2)
        } else {
            (8u32, len)
        };
        // Use top-level `read_memory` so OpenOCD 0.12.x returns the hex word list directly as the
        // JimTcl command result (`$target read_memory` outputs via `command_print` and returns "").
        let cmd = format!("read_memory 0x{address:08x} {width_bits} {count}");
        let raw = self.eval(&cmd).await?;
        parse_tcl_word_list(&raw, width_bits, len)
    }
}

fn connect_std_tcp(addr: SocketAddr) -> Result<TcpStream, String> {
    let stream =
        TcpStream::connect_timeout(&addr, TCL_CONNECT_TIMEOUT).map_err(|e| e.to_string())?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(TCL_RPC_TIMEOUT));
    let _ = stream.set_write_timeout(Some(TCL_RPC_TIMEOUT));
    Ok(stream)
}

fn eval_sync(
    stream: &mut TcpStream,
    frame: &[u8],
    seq: u64,
) -> Result<Result<String, String>, String> {
    stream.write_all(frame).map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;
    let ok_tag = format!("PINARA_OK#{seq}:");
    let err_tag = format!("PINARA_ERR#{seq}:");
    let mut pending = Vec::with_capacity(256);
    let mut chunk = [0u8; 1024];

    loop {
        while let Some(end_pos) = pending.iter().position(|&b| b == 0x1a) {
            let text = String::from_utf8_lossy(&pending[..end_pos]).into_owned();
            pending.drain(..=end_pos);
            if let Some(ok) = text.strip_prefix(&ok_tag) {
                return Ok(Ok(ok.trim().to_owned()));
            }
            if let Some(err) = text.strip_prefix(&err_tag) {
                return Ok(Err(err.trim().to_owned()));
            }
            // Compatibility with non-Tcl synthetic test servers speaking raw `OK:` / `ERR:` frames.
            if let Some(ok) = text.strip_prefix("OK:") {
                return Ok(Ok(ok.trim().to_owned()));
            }
            if let Some(err) = text.strip_prefix("ERR:") {
                return Ok(Err(err.trim().to_owned()));
            }
            // Otherwise ignore empty or intermediate OpenOCD `capture` / log flush `\x1a` frames.
        }

        let n = stream.read(&mut chunk).map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("OpenOCD Tcl RPC closed before frame terminator".to_owned());
        }
        if pending.len() + n > MAX_TCL_REPLY_BYTES {
            return Err("OpenOCD Tcl RPC response exceeded 256 KiB limit".to_owned());
        }
        pending.extend_from_slice(&chunk[..n]);
    }
}

pub(crate) fn parse_tcl_word_list(
    raw: &str,
    width_bits: u32,
    expected_bytes: usize,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(expected_bytes);
    for token in raw.split_whitespace() {
        let clean = token.trim_matches(|c| c == '{' || c == '}');
        if clean.is_empty() {
            continue;
        }
        let val = if let Some(hex) = clean
            .strip_prefix("0x")
            .or_else(|| clean.strip_prefix("0X"))
        {
            u64::from_str_radix(hex, 16).map_err(|e| e.to_string())?
        } else {
            clean.parse::<u64>().map_err(|e| e.to_string())?
        };
        match width_bits {
            8 => out.push(val as u8),
            16 => out.extend_from_slice(&(val as u16).to_le_bytes()),
            32 => out.extend_from_slice(&(val as u32).to_le_bytes()),
            64 => out.extend_from_slice(&val.to_le_bytes()),
            _ => return Err(format!("unsupported read_memory width {width_bits}")),
        }
    }
    if out.len() < expected_bytes {
        return Err(format!(
            "incomplete read_memory reply: got {} of {expected_bytes} bytes",
            out.len()
        ));
    }
    out.truncate(expected_bytes);
    Ok(out)
}

#[derive(Debug, Clone)]
pub(crate) struct RttWorkerExit {
    pub bridge_id: u64,
    pub reason: String,
}

/// Active TCP stream bridge attached to OpenOCD's `rtt server start <port> <channel>`.
pub struct RttBridge {
    bridge_id: u64,
    tcl_addr: SocketAddr,
    tcp_port: u16,
    stream_ctl: TcpStream,
    tx_downlink: Option<mpsc::UnboundedSender<Vec<u8>>>,
    cancelled: Arc<AtomicBool>,
    reader_thread: Option<std::thread::JoinHandle<()>>,
    writer_worker: Option<JoinHandle<()>>,
}

impl Drop for RttBridge {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        let _ = self.stream_ctl.shutdown(Shutdown::Both);
        self.tx_downlink.take();
        if let Some(worker) = self.writer_worker.take() {
            worker.abort();
        }
    }
}

impl RttBridge {
    pub async fn start(
        tcl_addr: SocketAddr,
        config: RttSessionConfig,
        events: mpsc::UnboundedSender<DebugEvent>,
    ) -> Result<(Self, RttStatus), String> {
        Self::start_with_exit_channel(0, tcl_addr, config, events, None).await
    }

    pub(crate) async fn start_with_exit_channel(
        bridge_id: u64,
        tcl_addr: SocketAddr,
        config: RttSessionConfig,
        events: mpsc::UnboundedSender<DebugEvent>,
        worker_exit_tx: Option<mpsc::UnboundedSender<RttWorkerExit>>,
    ) -> Result<(Self, RttStatus), String> {
        let id_escaped =
            escape_openocd_tcl_string(&config.control_block_id).map_err(|e| e.to_string())?;
        let rtt_port = TcpListener::bind(("127.0.0.1", 0))
            .and_then(|s| s.local_addr())
            .map_err(|e| e.to_string())?
            .port();
        let poll_ms = config.polling_interval_ms.clamp(5, 1_000);
        let size = config.size.max(64);

        let mut tcl = OpenOcdTclClient::connect(tcl_addr).await?;
        let _ = tcl.eval("rtt stop").await;
        tcl.eval(&format!(
            "rtt setup 0x{:08x} 0x{:x} \"{id_escaped}\"",
            config.address, size
        ))
        .await?;
        let _ = tcl.eval(&format!("rtt polling_interval {poll_ms}")).await;
        tcl.eval("rtt start").await?;
        let channels_info = tcl
            .eval(
                "if {[llength [info commands capture]] > 0} { capture \"rtt channels\" } else { rtt channels }",
            )
            .await
            .unwrap_or_default();
        if let Err(err) = tcl
            .eval(&format!("rtt server start {rtt_port} {}", config.channel))
            .await
        {
            let _ = tcl.eval("rtt stop").await;
            return Err(err);
        }

        let rtt_addr: SocketAddr = ([127, 0, 0, 1], rtt_port).into();
        let stream = match tokio::task::spawn_blocking(move || {
            let s = TcpStream::connect_timeout(&rtt_addr, TCL_CONNECT_TIMEOUT)
                .map_err(|e| e.to_string())?;
            let _ = s.set_nodelay(true);
            let _ = s.set_read_timeout(Some(Duration::from_millis(80)));
            let _ = s.set_write_timeout(Some(TCL_RPC_TIMEOUT));
            Ok::<TcpStream, String>(s)
        })
        .await
        {
            Ok(Ok(s)) => s,
            Ok(Err(err)) => {
                let _ = tcl.eval(&format!("rtt server stop {rtt_port}")).await;
                let _ = tcl.eval("rtt stop").await;
                return Err(err);
            }
            Err(err) => {
                let _ = tcl.eval(&format!("rtt server stop {rtt_port}")).await;
                let _ = tcl.eval("rtt stop").await;
                return Err(err.to_string());
            }
        };

        let status = RttStatus::Running {
            address: config.address,
            size,
            channel: config.channel,
            tcp_port: rtt_port,
            channels_info,
        };
        // Always announce `RttState::Running` BEFORE spawning the uplink reader so consumers
        // never observe `RttData` prior to `RttState::Running`.
        let _ = events.send(DebugEvent::RttState(status.clone()));

        let mut reader_stream = stream.try_clone().map_err(|e| e.to_string())?;
        let mut writer_stream = stream.try_clone().map_err(|e| e.to_string())?;
        let cancelled = Arc::new(AtomicBool::new(false));
        let reader_cancel = cancelled.clone();
        let writer_cancel = cancelled.clone();
        let reader_events = events.clone();
        let writer_events = events;
        let reader_exit_tx = worker_exit_tx.clone();
        let writer_exit_tx = worker_exit_tx;
        let (tx_downlink, mut rx_downlink) = mpsc::unbounded_channel::<Vec<u8>>();

        let reader_thread = std::thread::Builder::new()
            .name("pinara-rtt-rx".into())
            .spawn(move || {
                let mut buf = [0u8; 4096];
                while !reader_cancel.load(Ordering::Relaxed) {
                    match reader_stream.read(&mut buf) {
                        Ok(0) => {
                            if !reader_cancel.load(Ordering::Relaxed)
                                && let Some(tx) = &reader_exit_tx
                            {
                                let _ = tx.send(RttWorkerExit {
                                    bridge_id,
                                    reason: pinara_core::tr!("engine.debug.rtt_peer_disconnected")
                                        .into(),
                                });
                            }
                            break;
                        }
                        Ok(n) => {
                            if reader_events
                                .send(DebugEvent::RttData(buf[..n].to_vec()))
                                .is_err()
                            {
                                break;
                            }
                        }
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) =>
                        {
                            continue;
                        }
                        Err(e) => {
                            if !reader_cancel.load(Ordering::Relaxed)
                                && let Some(tx) = &reader_exit_tx
                            {
                                let _ = tx.send(RttWorkerExit {
                                    bridge_id,
                                    reason: pinara_core::tr!(
                                        "engine.debug.rtt_read_failed",
                                        err = e.to_string()
                                    ),
                                });
                            }
                            break;
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        let writer_worker = tokio::spawn(async move {
            while let Some(outbound) = rx_downlink.recv().await {
                if writer_cancel.load(Ordering::Relaxed) {
                    let _ = writer_events.send(DebugEvent::RttDownlinkOutcome(Err(
                        pinara_core::tr!("engine.debug.rtt_not_running").into(),
                    )));
                    break;
                }
                let res = tokio::task::spawn_blocking(move || {
                    let r = writer_stream
                        .write_all(&outbound)
                        .and_then(|()| writer_stream.flush());
                    (writer_stream, r)
                })
                .await;
                match res {
                    Ok((returned, Ok(()))) => {
                        writer_stream = returned;
                        let _ = writer_events.send(DebugEvent::RttDownlinkOutcome(Ok(())));
                    }
                    Ok((_, Err(io_err))) => {
                        let reason = pinara_core::tr!(
                            "engine.debug.rtt_write_failed",
                            err = io_err.to_string()
                        );
                        if !writer_cancel.load(Ordering::Relaxed) {
                            let _ = writer_events
                                .send(DebugEvent::RttDownlinkOutcome(Err(reason.clone())));
                            if let Some(tx) = &writer_exit_tx {
                                let _ = tx.send(RttWorkerExit { bridge_id, reason });
                            }
                        }
                        break;
                    }
                    Err(join_err) => {
                        let reason = pinara_core::tr!(
                            "engine.debug.rtt_write_failed",
                            err = join_err.to_string()
                        );
                        if !writer_cancel.load(Ordering::Relaxed) {
                            let _ = writer_events
                                .send(DebugEvent::RttDownlinkOutcome(Err(reason.clone())));
                            if let Some(tx) = &writer_exit_tx {
                                let _ = tx.send(RttWorkerExit { bridge_id, reason });
                            }
                        }
                        break;
                    }
                }
            }
        });

        Ok((
            Self {
                bridge_id,
                tcl_addr,
                tcp_port: rtt_port,
                stream_ctl: stream,
                tx_downlink: Some(tx_downlink),
                cancelled,
                reader_thread: Some(reader_thread),
                writer_worker: Some(writer_worker),
            },
            status,
        ))
    }

    pub fn send(&self, data: Vec<u8>) -> Result<(), String> {
        if data.is_empty() {
            return Ok(());
        }
        self.tx_downlink
            .as_ref()
            .ok_or_else(|| pinara_core::tr!("engine.debug.rtt_not_running").to_owned())?
            .send(data)
            .map_err(|_| pinara_core::tr!("engine.debug.rtt_not_running").to_owned())
    }

    pub async fn stop(self) -> Result<(), String> {
        self.stop_with_rpc(true).await
    }

    pub(crate) async fn stop_with_rpc(mut self, notify_openocd: bool) -> Result<(), String> {
        self.cancelled.store(true, Ordering::Relaxed);
        let _ = self.stream_ctl.shutdown(Shutdown::Both);
        self.tx_downlink.take();
        if let Some(worker) = self.writer_worker.take() {
            worker.abort();
            let _ = worker.await;
        }
        let tcl_addr = self.tcl_addr;
        let tcp_port = self.tcp_port;
        if let Some(handle) = self.reader_thread.take() {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = handle.join();
            })
            .await;
        }
        if !notify_openocd {
            return Ok(());
        }
        let mut errors = Vec::new();
        match OpenOcdTclClient::connect(tcl_addr).await {
            Ok(mut tcl) => {
                if let Err(err) = tcl.eval(&format!("rtt server stop {tcp_port}")).await {
                    errors.push(format!("rtt server stop {tcp_port}: {err}"));
                }
                if let Err(err) = tcl.eval("rtt stop").await {
                    errors.push(format!("rtt stop: {err}"));
                }
            }
            Err(err) => {
                errors.push(err);
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }
}

/// Session-scoped coordinator for non-halting Live Watch and RTT over OpenOCD Tcl RPC.
pub(crate) struct LiveRttController {
    tcl_addr: Option<SocketAddr>,
    elf_bytes: Arc<Vec<u8>>,
    gdb_executable: Option<PathBuf>,
    elf_path: Option<PathBuf>,
    tcl_client: Option<OpenOcdTclClient>,
    pub enabled: bool,
    pub expressions: Vec<String>,
    pub interval: Duration,
    next_tick: Option<Instant>,
    resolved: BTreeMap<String, LiveWatchResolvedTarget>,
    offline_failed: BTreeMap<String, String>,
    rtt: Option<RttBridge>,
    next_bridge_id: u64,
    worker_exit_tx: mpsc::UnboundedSender<RttWorkerExit>,
    worker_exit_rx: mpsc::UnboundedReceiver<RttWorkerExit>,
}

impl LiveRttController {
    pub fn new(tcl_addr: Option<SocketAddr>, elf_bytes: Arc<Vec<u8>>) -> Self {
        let (worker_exit_tx, worker_exit_rx) = mpsc::unbounded_channel();
        Self {
            tcl_addr,
            elf_bytes,
            gdb_executable: None,
            elf_path: None,
            tcl_client: None,
            enabled: false,
            expressions: Vec::new(),
            interval: Duration::from_millis(DEFAULT_LIVE_WATCH_INTERVAL_MS),
            next_tick: None,
            resolved: BTreeMap::new(),
            offline_failed: BTreeMap::new(),
            rtt: None,
            next_bridge_id: 1,
            worker_exit_tx,
            worker_exit_rx,
        }
    }

    pub fn with_offline_dwarf_resolver(
        mut self,
        gdb_executable: PathBuf,
        elf_path: PathBuf,
    ) -> Self {
        self.gdb_executable = Some(gdb_executable);
        self.elf_path = Some(elf_path);
        self
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        if self.enabled && !self.expressions.is_empty() && self.tcl_addr.is_some() {
            self.next_tick
        } else {
            None
        }
    }

    pub async fn recv_worker_exit(&mut self) -> Option<RttWorkerExit> {
        self.worker_exit_rx.recv().await
    }

    pub async fn handle_rtt_worker_exit(
        &mut self,
        exit: RttWorkerExit,
        events: &mpsc::UnboundedSender<DebugEvent>,
    ) {
        if self
            .rtt
            .as_ref()
            .is_some_and(|active| active.bridge_id == exit.bridge_id)
            && let Some(bridge) = self.rtt.take()
        {
            let final_msg = match bridge.stop().await {
                Ok(()) => exit.reason,
                Err(clean_err) => format!(
                    "{}; {}",
                    exit.reason,
                    pinara_core::tr!("engine.debug.rtt_stop_cleanup_failed", err = clean_err)
                ),
            };
            let _ = events.send(DebugEvent::RttState(RttStatus::Failed(final_msg)));
        }
    }

    pub fn cache_resolved(&mut self, target: LiveWatchResolvedTarget) {
        self.offline_failed.remove(&target.expression);
        self.resolved.insert(target.expression.clone(), target);
    }

    pub fn pending_offline_expressions(&self) -> Vec<String> {
        if !self.enabled {
            return Vec::new();
        }
        self.expressions
            .iter()
            .filter(|expr| {
                !self.resolved.contains_key(*expr) && !self.offline_failed.contains_key(*expr)
            })
            .cloned()
            .collect()
    }

    pub fn configure(&mut self, enabled: bool, expressions: Vec<String>, interval_ms: u64) {
        self.enabled = enabled;
        let mut clean = Vec::new();
        for expr in expressions {
            let trimmed = expr.trim();
            if !trimmed.is_empty()
                && !clean.iter().any(|e: &String| e == trimmed)
                && clean.len() < MAX_LIVE_WATCH_ITEMS
            {
                clean.push(trimmed.to_owned());
            }
        }
        self.expressions = clean;
        self.interval = Duration::from_millis(
            interval_ms.clamp(MIN_LIVE_WATCH_INTERVAL_MS, MAX_LIVE_WATCH_INTERVAL_MS),
        );
        if !self.enabled {
            self.next_tick = None;
            return;
        }
        self.resolve_from_elf_symtab();
        self.next_tick = if !self.expressions.is_empty() {
            Some(Instant::now())
        } else {
            None
        };
    }

    pub fn resolve_from_elf_symtab(&mut self) {
        if !self.enabled || self.elf_bytes.is_empty() {
            return;
        }
        for expr in &self.expressions {
            if self.resolved.contains_key(expr) {
                continue;
            }
            if let Some(sym) = find_elf_symbol(&self.elf_bytes, expr)
                && sym.is_object
                && sym.size > 0
                && sym.address != 0
            {
                let size = (sym.size as usize).clamp(1, MAX_LIVE_WATCH_ITEM_BYTES);
                self.offline_failed.remove(expr);
                self.resolved.insert(
                    expr.clone(),
                    LiveWatchResolvedTarget {
                        expression: expr.clone(),
                        address: sym.address,
                        byte_size: size,
                        kind: LiveWatchValueKind::from_c_type_and_size(None, size),
                        type_name: None,
                    },
                );
            }
        }
    }

    /// Resolves static global struct members or array element expressions (e.g. `g_telem.wave`)
    /// from DWARF debug info using a short-lived symbol-only GDB subprocess (no `target remote`,
    /// managed by a Windows Job Object) so adding expressions while `Running` never halts the MCU
    /// and stack-local variables (`base`) can never enter runtime Tcl memory sampling.
    pub async fn resolve_offline_via_dwarf(&mut self) {
        if !self.enabled {
            return;
        }
        let pending = self.pending_offline_expressions();
        if pending.is_empty() {
            return;
        }

        let mut candidates = Vec::new();
        for expr in pending {
            let trimmed = expr.trim();
            if validate_readonly_expression(trimmed).is_err()
                || trimmed.contains("->")
                || trimmed.starts_with('*')
                || trimmed.starts_with('$')
            {
                let msg =
                    pinara_core::tr!("engine.debug.live_watch_requires_static_symbol").to_string();
                self.offline_failed.insert(expr, msg);
            } else {
                candidates.push(expr);
            }
        }
        if candidates.is_empty() {
            return;
        }

        let (Some(gdb_exe), Some(elf_path)) = (&self.gdb_executable, &self.elf_path) else {
            return;
        };

        let Ok(group) = DebugProcesses::new() else {
            return;
        };
        let cwd = elf_path.parent().unwrap_or_else(|| Path::new("."));
        let args = [
            "--nx",
            "--quiet",
            "--interpreter=mi3",
            "-iex",
            "set auto-load off",
        ]
        .map(str::to_owned);
        let Ok(mut child) = group.spawn(gdb_exe, &args, cwd) else {
            return;
        };
        if let Some(mut stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let _ = io::copy(&mut BufReader::new(&mut stderr), &mut io::sink()).await;
            });
        }

        let mut resolved_batch = Vec::new();
        let sym_arg = super::gdb_mi::encode_mi_host_path_arg(elf_path, Some(cwd));
        let elf_bytes = self.elf_bytes.clone();
        let query_res = timeout(Duration::from_secs(4), async {
            let mut gdb = Gdb::new(&mut child, TaskId(0), cwd.to_owned(), cwd.to_owned());
            gdb.command_bytes("-file-exec-and-symbols", &[&sym_arg], "done")
                .await?;
            for expr in &candidates {
                let addr_reply = gdb
                    .request(
                        "-data-evaluate-expression",
                        &[&format!("(unsigned long long)&({expr})")],
                    )
                    .await?;
                let size_reply = gdb
                    .request(
                        "-data-evaluate-expression",
                        &[&format!("(unsigned long long)sizeof({expr})")],
                    )
                    .await?;
                let mut type_name = None;
                let whatis_reply = gdb
                    .request(
                        "-interpreter-exec",
                        &["console", &format!("whatis ({expr})")],
                    )
                    .await?;
                if whatis_reply.class == "done" {
                    for line in gdb.last_console_output.lines() {
                        if let Some(ty) = line.trim().strip_prefix("type =") {
                            let clean = ty.trim();
                            if !clean.is_empty() {
                                type_name = Some(clean.to_owned());
                                break;
                            }
                        }
                    }
                }

                let is_function_type = type_name
                    .as_deref()
                    .is_some_and(|ty| ty.contains('(') && !ty.contains("(*"));
                if is_function_type {
                    continue;
                }

                let address = parse_mi_u64_value(&addr_reply.fields);
                let raw_size = parse_mi_u64_value(&size_reply.fields).map(|n| n as usize);
                if let (Some(address), Some(raw_size)) = (address, raw_size)
                    && raw_size > 0
                    && address != 0
                {
                    if elf_has_static_object_covering(&elf_bytes, address, raw_size) == Some(false)
                    {
                        continue;
                    }
                    let byte_size = raw_size.clamp(1, MAX_LIVE_WATCH_ITEM_BYTES);
                    let kind =
                        LiveWatchValueKind::from_c_type_and_size(type_name.as_deref(), byte_size);
                    resolved_batch.push(LiveWatchResolvedTarget {
                        expression: expr.clone(),
                        address,
                        byte_size: kind.byte_len(),
                        kind,
                        type_name,
                    });
                }
            }
            let _ = gdb.request("-gdb-exit", &[]).await;
            Ok::<(), String>(())
        })
        .await;

        let _ = child.kill().await;
        let _ = query_res;

        for item in resolved_batch {
            self.cache_resolved(item);
        }
        for expr in candidates {
            if !self.resolved.contains_key(&expr) {
                let msg =
                    pinara_core::tr!("engine.debug.live_watch_requires_static_symbol").to_string();
                self.offline_failed.insert(expr, msg);
            }
        }
    }

    pub async fn sample_tick(
        &mut self,
        target_running: bool,
        events: &mpsc::UnboundedSender<DebugEvent>,
    ) {
        if !self.enabled || self.expressions.is_empty() {
            self.next_tick = None;
            return;
        }
        let Some(addr) = self.tcl_addr else {
            self.next_tick = None;
            return;
        };

        if !self.pending_offline_expressions().is_empty() {
            self.resolve_offline_via_dwarf().await;
        }

        if self.tcl_client.is_none() && !self.resolved.is_empty() {
            match OpenOcdTclClient::connect(addr).await {
                Ok(client) => self.tcl_client = Some(client),
                Err(err) => {
                    let msg = pinara_core::tr!("engine.debug.live_watch_unavailable", err = err);
                    let samples = self
                        .expressions
                        .iter()
                        .map(|expr| LiveWatchSample {
                            expression: expr.clone(),
                            address: self.resolved.get(expr).map(|r| r.address),
                            type_name: self.resolved.get(expr).and_then(|r| r.type_name.clone()),
                            value: Err(msg.clone()),
                        })
                        .collect();
                    let _ = events.send(DebugEvent::LiveWatchSampled {
                        timestamp_ms: current_unix_ms(),
                        target_running,
                        samples,
                    });
                    self.next_tick = Some(Instant::now() + self.interval);
                    return;
                }
            }
        }

        let mut samples = Vec::with_capacity(self.expressions.len());
        let mut drop_client = false;
        for expr in &self.expressions {
            let Some(spec) = self.resolved.get(expr).cloned() else {
                let err_msg = self.offline_failed.get(expr).cloned().unwrap_or_else(|| {
                    pinara_core::tr!("engine.debug.live_watch_unresolved_while_running").to_owned()
                });
                samples.push(LiveWatchSample {
                    expression: expr.clone(),
                    address: None,
                    type_name: None,
                    value: Err(err_msg),
                });
                continue;
            };
            if self.tcl_client.is_none() {
                match OpenOcdTclClient::connect(addr).await {
                    Ok(client) => self.tcl_client = Some(client),
                    Err(err) => {
                        samples.push(LiveWatchSample {
                            expression: expr.clone(),
                            address: Some(spec.address),
                            type_name: spec.type_name.clone(),
                            value: Err(pinara_core::tr!(
                                "engine.debug.live_watch_unavailable",
                                err = err
                            )),
                        });
                        continue;
                    }
                }
            }
            let res = match self.tcl_client.as_mut() {
                Some(client) => client.read_memory_bytes(spec.address, spec.byte_size).await,
                None => Err("OpenOCD Tcl RPC disconnected".to_owned()),
            };
            let value = match res {
                Ok(bytes) => spec
                    .kind
                    .format_le_bytes(&bytes)
                    .ok_or_else(|| "decode failed".to_owned()),
                Err(err) => {
                    if err.contains("closed") || err.contains("timed out") {
                        drop_client = true;
                    }
                    Err(err)
                }
            };
            samples.push(LiveWatchSample {
                expression: expr.clone(),
                address: Some(spec.address),
                type_name: spec.type_name.clone(),
                value,
            });
        }
        if drop_client {
            self.tcl_client = None;
        }
        let _ = events.send(DebugEvent::LiveWatchSampled {
            timestamp_ms: current_unix_ms(),
            target_running,
            samples,
        });
        self.next_tick = Some(Instant::now() + self.interval);
    }

    pub async fn start_rtt(
        &mut self,
        mut config: RttSessionConfig,
        events: &mpsc::UnboundedSender<DebugEvent>,
    ) {
        if let Some(prev) = self.rtt.take() {
            let _ = prev.stop().await;
        }
        let _ = events.send(DebugEvent::RttState(RttStatus::Starting));
        let Some(addr) = self.tcl_addr else {
            let _ = events.send(DebugEvent::RttState(RttStatus::Failed(pinara_core::tr!(
                "engine.debug.rtt_start_failed",
                err = "no OpenOCD Tcl port"
            ))));
            return;
        };
        if config.prefer_elf_symbol || (config.address == 0 && config.size == 0) {
            if let Some(sym) = find_elf_symbol(&self.elf_bytes, "_SEGGER_RTT")
                && sym.is_object
                && sym.address != 0
            {
                config.address = sym.address;
                config.size = (sym.size as u32).max(64);
            } else if config.address == 0 {
                config.address = 0x2000_0000;
            }
        }
        let bridge_id = self.next_bridge_id;
        self.next_bridge_id = self.next_bridge_id.wrapping_add(1);
        match RttBridge::start_with_exit_channel(
            bridge_id,
            addr,
            config,
            events.clone(),
            Some(self.worker_exit_tx.clone()),
        )
        .await
        {
            Ok((bridge, _status)) => {
                self.rtt = Some(bridge);
            }
            Err(err) => {
                let _ = events.send(DebugEvent::RttState(RttStatus::Failed(pinara_core::tr!(
                    "engine.debug.rtt_start_failed",
                    err = err
                ))));
            }
        }
    }

    pub async fn stop_rtt(&mut self, events: &mpsc::UnboundedSender<DebugEvent>) {
        if let Some(bridge) = self.rtt.take()
            && let Err(err) = bridge.stop().await
        {
            let _ = events.send(DebugEvent::RttState(RttStatus::Failed(pinara_core::tr!(
                "engine.debug.rtt_stop_cleanup_failed",
                err = err
            ))));
            return;
        }
        let _ = events.send(DebugEvent::RttState(RttStatus::Stopped));
    }

    pub fn write_rtt(&self, data: Vec<u8>, events: &mpsc::UnboundedSender<DebugEvent>) {
        let res = match &self.rtt {
            Some(bridge) => bridge.send(data),
            None => Err(pinara_core::tr!("engine.debug.rtt_not_running").to_owned()),
        };
        if let Err(err) = res {
            let _ = events.send(DebugEvent::RttDownlinkOutcome(Err(err.clone())));
            let _ = events.send(DebugEvent::RttState(RttStatus::Failed(err)));
        }
    }

    pub async fn shutdown(&mut self) {
        self.shutdown_with_rpc(true).await;
    }

    pub(crate) async fn shutdown_with_rpc(&mut self, notify_openocd: bool) {
        self.tcl_client = None;
        if let Some(bridge) = self.rtt.take() {
            let _ = bridge.stop_with_rpc(notify_openocd).await;
        }
    }
}

fn parse_mi_u64_value(fields: &[super::gdb_mi::MiField]) -> Option<u64> {
    let raw = field_text(fields, "value")?;
    let token = raw.split_whitespace().next()?.trim();
    if let Some(hex) = token
        .strip_prefix("0x")
        .or_else(|| token.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16).ok()
    } else {
        token.parse::<u64>().ok()
    }
}
