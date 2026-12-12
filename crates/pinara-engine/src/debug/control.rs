use std::collections::HashMap;
use std::path::{Path, PathBuf};

use tokio::sync::{mpsc, oneshot};

use super::{
    DebugState, FaultInspectionSnapshot, FrameContext, LiveWatchSample, LocalVariable,
    MemoryPageData, RttSessionConfig, RttStatus, StopId, StopOverview, StopPolicy,
    SvdRegisterReadSpec, WatchChildPage, WatchChildSegment, WatchEntrySnapshot,
    gdb_mi::{MiField, MiResult, MiValue},
    live::LiveRttController,
    transport::{Gdb, error_message},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceLine {
    pub path: PathBuf,
    pub line: u32,
}

#[derive(Clone, Debug)]
pub struct BoundBreakpoint {
    pub number: u32,
    pub actual: SourceLine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BreakpointEdit {
    Bind,
    Disable,
    Remove,
}

#[derive(Clone, Debug)]
pub struct BreakpointCommand {
    pub requested: SourceLine,
    pub edit: BreakpointEdit,
    pub number: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunAction {
    Continue,
    Interrupt,
    Next,
    Step,
    Finish,
}

#[derive(Debug)]
pub enum DebugCommand {
    Breakpoint(BreakpointCommand),
    Run(RunAction),
    InspectStop(StopId),
    InspectFrame(FrameContext),
    Evaluate(FrameContext, String),
    EvaluateWatchBatch {
        frame: FrameContext,
        expressions: Vec<String>,
    },
    ExpandWatchChildren {
        frame: FrameContext,
        expression: String,
        path: Vec<WatchChildSegment>,
        offset: usize,
        limit: usize,
    },
    ReadMemoryPage {
        frame: FrameContext,
        request_id: u64,
        address_expr: String,
        page_offset: i64,
        length: usize,
    },
    ReadSvdRegisters {
        stop: StopId,
        catalog_seq: u64,
        peripheral: String,
        registers: Vec<SvdRegisterReadSpec>,
    },
    InspectFault(StopId),
    ConfigureLiveWatch {
        enabled: bool,
        expressions: Vec<String>,
        interval_ms: u64,
    },
    StartRtt(RttSessionConfig),
    StopRtt,
    WriteRtt(Vec<u8>),
}

#[derive(Debug)]
pub enum DebugEvent {
    State(DebugState),
    EntryReached,
    Stopped {
        stop: StopId,
        reason: String,
        source: Option<SourceLine>,
    },
    Overview(StopId, StopOverview),
    Locals(FrameContext, Result<Vec<LocalVariable>, String>),
    Evaluated(FrameContext, String, Result<String, String>),
    WatchBatchEvaluated {
        frame: FrameContext,
        results: Vec<(String, Result<WatchEntrySnapshot, String>)>,
    },
    WatchChildrenLoaded {
        frame: FrameContext,
        expression: String,
        path: Vec<WatchChildSegment>,
        offset: usize,
        result: Result<WatchChildPage, String>,
    },
    MemoryPageLoaded {
        frame: FrameContext,
        request_id: u64,
        address_expr: String,
        page_offset: i64,
        length: usize,
        result: Result<MemoryPageData, String>,
    },
    SvdRegistersLoaded {
        stop: StopId,
        catalog_seq: u64,
        peripheral: String,
        values: Vec<(String, Result<u64, String>)>,
    },
    FaultInspected {
        stop: StopId,
        result: Result<Box<FaultInspectionSnapshot>, String>,
    },
    LiveWatchSampled {
        timestamp_ms: u64,
        target_running: bool,
        samples: Vec<LiveWatchSample>,
    },
    RttState(RttStatus),
    RttData(Vec<u8>),
    RttDownlinkOutcome(Result<(), String>),
    Breakpoint(BreakpointCommand, Result<Option<BoundBreakpoint>, String>),
    RunResult(Result<(), String>),
}

pub struct DebugControls {
    pub initial: Vec<SourceLine>,
    pub commands: mpsc::UnboundedReceiver<DebugCommand>,
    pub events: mpsc::UnboundedSender<DebugEvent>,
}

pub(super) fn field_bytes<'a>(fields: &'a [MiField], key: &str) -> Option<&'a [u8]> {
    fields.iter().find_map(|f| match &f.value {
        MiValue::Const(bytes) if f.name == key => Some(bytes.as_slice()),
        _ => None,
    })
}

pub(super) fn field_text(fields: &[MiField], key: &str) -> Option<String> {
    field_bytes(fields, key).map(crate::platform::decode_process_output_mixed)
}

pub(super) fn tuple<'a>(fields: &'a [MiField], key: &str) -> Option<&'a [MiField]> {
    fields.iter().find_map(|f| match &f.value {
        MiValue::Tuple(fields) if f.name == key => Some(fields.as_slice()),
        _ => None,
    })
}

/// Generates deduplicated candidate path strings from raw MI `fullname`/`file` bytes in priority order:
/// UTF-8 first, then host ACP (`CP_ACP`), then strict GB18030/CP936 (for CP936 sequences like `目录` =
/// `C4 BF C2 BC` that are accidentally valid UTF-8 `Ŀ¼`), then mixed lossy decoding.
pub(crate) fn decode_mi_path_candidates(raw: &[u8]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(4);
    let mut push_unique = |s: String| {
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    };

    if let Ok(utf8) = std::str::from_utf8(raw) {
        push_unique(utf8.to_owned());
    }
    if !raw.is_ascii() {
        if let Some(acp) = crate::platform::decode_host_ansi(raw) {
            push_unique(acp);
        }
        if let Some(gbk) = pinara_core::decode_gb18030_strict(raw) {
            push_unique(gbk);
        }
    }
    push_unique(crate::platform::decode_process_output_mixed(raw));
    out
}

pub(crate) fn resolve_mi_path_bytes_with<F>(
    raw: &[u8],
    workspace_root: Option<&Path>,
    working_dir: Option<&Path>,
    mut is_file: F,
) -> Option<(PathBuf, bool)>
where
    F: FnMut(&Path) -> bool,
{
    if raw.is_empty() {
        return None;
    }
    let candidates = decode_mi_path_candidates(raw);
    let mut first_fallback: Option<PathBuf> = None;

    for cand in candidates {
        let unified = cand.replace(['/', '\\'], std::path::MAIN_SEPARATOR_STR);
        let p = PathBuf::from(&unified);
        if p.is_absolute() || pinara_core::starts_with_windows_drive(&unified) {
            let clean = pinara_core::normalize_lexical_path(
                &pinara_core::strip_windows_verbatim_prefix(&p),
            );
            if first_fallback.is_none() {
                first_fallback = Some(clean.clone());
            }
            if is_file(&clean) {
                return Some((clean, true));
            }
        } else {
            if first_fallback.is_none() {
                first_fallback = Some(p.clone());
            }
            for base in [working_dir, workspace_root].into_iter().flatten() {
                let joined = pinara_core::normalize_lexical_path(
                    &pinara_core::strip_windows_verbatim_prefix(&base.join(&p)),
                );
                if is_file(&joined) {
                    return Some((joined, true));
                }
            }
        }
    }

    first_fallback.map(|p| (p, false))
}

pub(crate) fn resolve_mi_raw_source_pair_sync(
    fullname: Option<&[u8]>,
    file: Option<&[u8]>,
    line: u32,
    workspace_root: Option<&Path>,
    working_dir: Option<&Path>,
    cache: &mut HashMap<Vec<u8>, PathBuf>,
) -> Option<SourceLine> {
    if line == 0 {
        return None;
    }
    const MAX_MI_PATH_CACHE_ENTRIES: usize = 1024;
    let mut first_fallback: Option<PathBuf> = None;

    for raw in [fullname, file].into_iter().flatten() {
        if raw.is_empty() {
            continue;
        }
        if let Some(cached) = cache.get(raw) {
            return Some(SourceLine {
                path: cached.clone(),
                line,
            });
        }
        if let Some((resolved, exists)) =
            resolve_mi_path_bytes_with(raw, workspace_root, working_dir, |p| p.is_file())
        {
            if exists {
                if cache.len() < MAX_MI_PATH_CACHE_ENTRIES {
                    cache.insert(raw.to_vec(), resolved.clone());
                }
                return Some(SourceLine {
                    path: resolved,
                    line,
                });
            }
            if first_fallback.is_none() {
                first_fallback = Some(resolved);
            }
        }
    }

    first_fallback.map(|path| SourceLine { path, line })
}

pub(super) type RawMiSourceFields = (Option<Vec<u8>>, Option<Vec<u8>>, u32);

pub(super) fn extract_raw_mi_source_fields(fields: &[MiField]) -> Option<RawMiSourceFields> {
    let line: u32 = field_text(fields, "line")?.parse().ok()?;
    if line == 0 {
        return None;
    }
    let fullname = field_bytes(fields, "fullname")
        .filter(|b| !b.is_empty())
        .map(<[u8]>::to_vec);
    let file = field_bytes(fields, "file")
        .filter(|b| !b.is_empty())
        .map(<[u8]>::to_vec);
    if fullname.is_none() && file.is_none() {
        return None;
    }
    Some((fullname, file, line))
}

impl Gdb {
    // A failed hardware insert can leave an enabled GDB breakpoint behind.
    // Allocate its number first, so an enable failure can always be rolled back.
    pub(super) async fn insert_breakpoint(
        &mut self,
        location: &[&str],
    ) -> Result<MiResult, String> {
        let byte_args: Vec<&[u8]> = location.iter().map(|s| s.as_bytes()).collect();
        self.insert_breakpoint_bytes(&byte_args).await
    }

    pub(super) async fn insert_breakpoint_bytes(
        &mut self,
        location: &[&[u8]],
    ) -> Result<MiResult, String> {
        let mut args: Vec<&[u8]> = vec![b"-d", b"-h"];
        args.extend_from_slice(location);
        let created = self.request_bytes("-break-insert", &args).await?;
        if created.class != "done" {
            return Ok(created);
        }
        let number = tuple(&created.fields, "bkpt")
            .and_then(|fields| field_text(fields, "number"))
            .ok_or_else(|| pinara_core::tr!("engine.debug.gdb_missing_breakpoint_number"))?;
        let enabled = self.request("-break-enable", &[&number]).await?;
        if enabled.class != "done" {
            self.command("-break-delete", &[&number], "done").await?;
            return Ok(enabled);
        }
        Ok(created)
    }

    /// Reads `len` bytes from target `address` via GDB MI `-data-read-memory-bytes` (chunked for MI safety),
    /// requiring every requested byte offset to be returned by the target.
    pub(super) async fn read_memory_bytes(
        &mut self,
        address: u64,
        len: usize,
    ) -> Result<Vec<u8>, String> {
        const CHUNK_SIZE: usize = 2048;
        let mut total = Vec::with_capacity(len);
        let mut cursor = 0usize;
        while cursor < len {
            let chunk_len = (len - cursor).min(CHUNK_SIZE);
            let chunk_addr = address
                .checked_add(cursor as u64)
                .ok_or_else(|| "target memory read address overflow".to_string())?;
            let addr_arg = format!("0x{chunk_addr:08X}");
            let len_arg = chunk_len.to_string();
            let reply = self
                .request("-data-read-memory-bytes", &[&addr_arg, &len_arg])
                .await?;
            if reply.class != "done" {
                return Err(format!(
                    "-data-read-memory-bytes {addr_arg}: {}",
                    error_message(reply)
                ));
            }
            let list = reply
                .fields
                .iter()
                .find_map(|f| match &f.value {
                    MiValue::List(items) if f.name == "memory" => Some(items),
                    _ => None,
                })
                .ok_or_else(|| {
                    pinara_core::tr!("engine.debug.gdb_missing_field", key = "memory")
                })?;

            let mut chunk_buf = vec![0u8; chunk_len];
            let mut covered = vec![false; chunk_len];
            for item in list {
                let MiValue::Tuple(fields) = item else {
                    return Err(
                        pinara_core::tr!("engine.debug.gdb_list_item_missing_fields").into(),
                    );
                };
                let off_hex = field_text(fields, "offset").unwrap_or_else(|| "0x0".to_string());
                let off_u64 = u64::from_str_radix(
                    off_hex
                        .trim()
                        .trim_start_matches("0x")
                        .trim_start_matches("0X"),
                    16,
                )
                .map_err(|_| "invalid memory block offset".to_string())?;
                let contents = field_text(fields, "contents").ok_or_else(|| {
                    pinara_core::tr!("engine.debug.gdb_missing_field", key = "contents")
                })?;
                let hex = contents.trim();
                if hex.is_empty() || !hex.len().is_multiple_of(2) {
                    return Err("invalid memory block hex contents".to_string());
                }
                let mut block = Vec::with_capacity(hex.len() / 2);
                let raw = hex.as_bytes();
                let mut i = 0;
                while i < raw.len() {
                    let s = std::str::from_utf8(&raw[i..i + 2])
                        .map_err(|_| "non-ASCII hex byte in memory read".to_string())?;
                    let b = u8::from_str_radix(s, 16)
                        .map_err(|_| "invalid hex digit in memory read".to_string())?;
                    block.push(b);
                    i += 2;
                }
                let off = usize::try_from(off_u64)
                    .map_err(|_| "memory block offset overflow".to_string())?;
                let end = off
                    .checked_add(block.len())
                    .filter(|&e| e <= chunk_len)
                    .ok_or_else(|| "memory block exceeds requested chunk range".to_string())?;
                chunk_buf[off..end].copy_from_slice(&block);
                covered[off..end].fill(true);
            }
            if covered.iter().any(|&c| !c) {
                return Err(format!(
                    "incomplete target memory read at 0x{chunk_addr:08X} ({chunk_len} B)"
                ));
            }
            total.extend_from_slice(&chunk_buf);
            cursor += chunk_len;
        }
        Ok(total)
    }

    pub(super) async fn apply(
        &mut self,
        command: DebugCommand,
        events: &mpsc::UnboundedSender<DebugEvent>,
    ) -> Result<(), String> {
        let _ = self.apply_with_live(command, None, None, events).await?;
        Ok(())
    }

    pub(crate) async fn apply_with_live(
        &mut self,
        command: DebugCommand,
        mut live: Option<&mut LiveRttController>,
        stop_rx: Option<&mut oneshot::Receiver<StopPolicy>>,
        events: &mpsc::UnboundedSender<DebugEvent>,
    ) -> Result<Option<StopPolicy>, String> {
        let event = match command {
            DebugCommand::InspectStop(stop) if self.at_stop(stop) => {
                DebugEvent::Overview(stop, self.stop_overview(stop).await?)
            }
            DebugCommand::InspectFrame(frame) if self.at_stop(frame.stop) => {
                DebugEvent::Locals(frame, self.frame_locals(frame).await?)
            }
            DebugCommand::Evaluate(frame, expression) if self.at_stop(frame.stop) => {
                let result = self.evaluate(frame, &expression).await?;
                DebugEvent::Evaluated(frame, expression, result)
            }
            DebugCommand::EvaluateWatchBatch { frame, expressions } if self.at_stop(frame.stop) => {
                let (results, interrupted) = self
                    .evaluate_watch_batch(frame, &expressions, stop_rx)
                    .await?;
                if let Some(policy) = interrupted {
                    return Ok(Some(policy));
                }
                DebugEvent::WatchBatchEvaluated { frame, results }
            }
            DebugCommand::ExpandWatchChildren {
                frame,
                expression,
                path,
                offset,
                limit,
            } if self.at_stop(frame.stop) => {
                let result = self
                    .expand_watch_children(frame, &expression, &path, offset, limit)
                    .await?;
                DebugEvent::WatchChildrenLoaded {
                    frame,
                    expression,
                    path,
                    offset,
                    result,
                }
            }
            DebugCommand::ReadMemoryPage {
                frame,
                request_id,
                address_expr,
                page_offset,
                length,
            } if self.at_stop(frame.stop) => {
                let clamped_length =
                    length.clamp(super::MEMORY_MIN_PAGE_SIZE, super::MEMORY_MAX_PAGE_SIZE);
                let result = self
                    .read_memory_page(frame, &address_expr, page_offset, clamped_length)
                    .await?;
                DebugEvent::MemoryPageLoaded {
                    frame,
                    request_id,
                    address_expr,
                    page_offset,
                    length: clamped_length,
                    result,
                }
            }
            DebugCommand::ReadSvdRegisters {
                stop,
                catalog_seq,
                peripheral,
                registers,
            } if self.at_stop(stop) => {
                let (values, interrupted) =
                    self.read_svd_registers(stop, &registers, stop_rx).await?;
                if let Some(policy) = interrupted {
                    return Ok(Some(policy));
                }
                DebugEvent::SvdRegistersLoaded {
                    stop,
                    catalog_seq,
                    peripheral,
                    values,
                }
            }
            DebugCommand::InspectFault(stop) if self.at_stop(stop) => {
                let result = self.inspect_fault(stop).await?.map(Box::new);
                DebugEvent::FaultInspected { stop, result }
            }
            DebugCommand::ConfigureLiveWatch {
                enabled,
                expressions,
                interval_ms,
            } => {
                if let Some(ctrl) = live.as_deref_mut() {
                    ctrl.configure(enabled, expressions, interval_ms);
                    if ctrl.enabled && !ctrl.pending_offline_expressions().is_empty() {
                        ctrl.resolve_offline_via_dwarf().await;
                    }
                }
                return Ok(None);
            }
            DebugCommand::StartRtt(config) => {
                if let Some(ctrl) = live.as_deref_mut() {
                    ctrl.start_rtt(config, events).await;
                }
                return Ok(None);
            }
            DebugCommand::StopRtt => {
                if let Some(ctrl) = live.as_deref_mut() {
                    ctrl.stop_rtt(events).await;
                }
                return Ok(None);
            }
            DebugCommand::WriteRtt(bytes) => {
                if let Some(ctrl) = live.as_deref() {
                    ctrl.write_rtt(bytes, events);
                }
                return Ok(None);
            }
            DebugCommand::InspectStop(_)
            | DebugCommand::InspectFrame(_)
            | DebugCommand::Evaluate(..)
            | DebugCommand::EvaluateWatchBatch { .. }
            | DebugCommand::ExpandWatchChildren { .. }
            | DebugCommand::ReadMemoryPage { .. }
            | DebugCommand::ReadSvdRegisters { .. }
            | DebugCommand::InspectFault(_) => return Ok(None),
            DebugCommand::Run(action) => {
                let (operation, state, class) = match action {
                    RunAction::Continue => ("-exec-continue", DebugState::Halted, "running"),
                    RunAction::Interrupt => ("-exec-interrupt", DebugState::Running, "done"),
                    RunAction::Next => ("-exec-next", DebugState::Halted, "running"),
                    RunAction::Step => ("-exec-step", DebugState::Halted, "running"),
                    RunAction::Finish => ("-exec-finish", DebugState::Halted, "running"),
                };
                let result = if self.target != Some(state) {
                    Err(pinara_core::tr!("engine.debug.target_state_changed").into())
                } else {
                    let before = self.exec_sequence;
                    let reply = self.request(operation, &[]).await?;
                    if reply.class == class {
                        // MI can acknowledge before *running / *stopped, or deliver it first.
                        self.wait_exec_after(before).await?;
                        Ok(())
                    } else {
                        Err(error_message(reply))
                    }
                };
                DebugEvent::RunResult(result)
            }
            DebugCommand::Breakpoint(cmd) => {
                let result = if self.target != Some(DebugState::Halted) {
                    Err(pinara_core::tr!("engine.debug.halt_before_edit_breakpoints").into())
                } else if cmd.edit == BreakpointEdit::Bind {
                    let path = pinara_core::strip_windows_verbatim_prefix(&cmd.requested.path);
                    let file = path.to_string_lossy().replace('\\', "/");
                    let line = cmd.requested.line.to_string();
                    let mut reply = self
                        .insert_breakpoint(&["--source", &file, "--line", &line])
                        .await?;
                    // MinGW GCC and Keil AC5 emit CP_ACP (GBK) paths in DWARF on Chinese Windows,
                    // while Clang / AC6 emit UTF-8; retry with host-ANSI bytes when UTF-8 lookup fails.
                    if reply.class != "done"
                        && !file.is_ascii()
                        && let Some(ansi_file) = crate::platform::encode_host_ansi(&file)
                        && ansi_file != file.as_bytes()
                    {
                        reply = self
                            .insert_breakpoint_bytes(&[
                                b"--source",
                                &ansi_file,
                                b"--line",
                                line.as_bytes(),
                            ])
                            .await?;
                    }
                    if reply.class == "done" {
                        // A successful insert owns a backend breakpoint. If it cannot be
                        // identified, end the session so it cannot run with an invisible one.
                        let fields = tuple(&reply.fields, "bkpt").ok_or_else(|| {
                            pinara_core::tr!("engine.debug.gdb_missing_breakpoint_record")
                        })?;
                        let number = field_text(fields, "number")
                            .and_then(|n| n.parse().ok())
                            .ok_or_else(|| {
                                pinara_core::tr!("engine.debug.gdb_missing_breakpoint_number")
                            })?;
                        if let Some(actual) = self.resolve_source_line(fields).await {
                            Ok(Some(BoundBreakpoint { number, actual }))
                        } else {
                            self.command("-break-delete", &[&number.to_string()], "done")
                                .await?;
                            Err(pinara_core::tr!("engine.debug.breakpoint_not_single_line").into())
                        }
                    } else {
                        Err(error_message(reply))
                    }
                } else if let Some(number) = cmd.number {
                    let reply = self
                        .request("-break-delete", &[&number.to_string()])
                        .await?;
                    if reply.class == "done" {
                        Ok(None)
                    } else {
                        Err(error_message(reply))
                    }
                } else {
                    Ok(None)
                };
                DebugEvent::Breakpoint(cmd, result)
            }
        };
        let _ = events.send(event);
        Ok(None)
    }
}
