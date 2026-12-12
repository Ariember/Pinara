use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::{
    AppContext as _, Entity, PathPromptOptions, Subscription,
    component::input::{InputEvent, InputState},
};
use pinara_core::{
    BoundedLogBuffer, BuildLogStream, BuildStage, ElfSymbolInfo, LogBufferLimits, SvdAssetRef,
    SvdDeviceCatalog, SvdPeripheral, SvdReadSafety, find_elf_symbol, is_fault_stop,
    strip_windows_verbatim_prefix,
};
use pinara_engine::debug::{
    FaultInspectionSnapshot, FrameContext, LiveWatchSample, LocalVariable,
    MEMORY_DEFAULT_PAGE_SIZE, MemoryPageData, MemoryViewMode, RttSessionConfig, RttStatus, StopId,
    StopOverview, SvdRegisterReadSpec, WATCH_DEFAULT_PAGE_SIZE, WatchChildPage, WatchChildSegment,
    WatchEntrySnapshot, discover_local_svd_candidates, load_svd_catalog,
    resolve_preferred_svd_asset,
};
use pinara_engine::persistence::{
    DEFAULT_LIVE_WATCH_INTERVAL_MS, PersistedRttConfig, WorkspaceDebugInspectionState,
};
use pinara_engine::process::CancelToken;

use super::*;

#[path = "inspection_views.rs"]
mod views;

#[cfg(test)]
#[path = "../flash/tests/ioc.rs"]
mod ioc_tests;

const RTT_LOG_MAX_LINES: usize = 4_000;
const RTT_LOG_MAX_BYTES: usize = 512 * 1024;
const RTT_HEX_TAIL_MAX_BYTES: usize = 8 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InspectionSection {
    #[default]
    StackWatch,
    Memory,
    Peripherals,
    Fault,
    LiveRtt,
}

#[derive(Clone, Debug)]
pub struct WatchEntryUi {
    pub expression: String,
    pub last_result: Option<Result<WatchEntrySnapshot, String>>,
    pub prev_stop_value: Option<String>,
    pub evaluated_stop: Option<StopId>,
    pub changed: bool,
}

impl WatchEntryUi {
    pub fn new(expression: String) -> Self {
        Self {
            expression,
            last_result: None,
            prev_stop_value: None,
            evaluated_stop: None,
            changed: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct WatchNodeKey {
    pub root_expression: String,
    pub path_keys: Vec<String>,
}

impl WatchNodeKey {
    pub fn root(expression: &str) -> Self {
        Self {
            root_expression: expression.to_owned(),
            path_keys: Vec::new(),
        }
    }

    pub fn child(&self, exp: &str) -> Self {
        let mut next = self.path_keys.clone();
        next.push(exp.to_owned());
        Self {
            root_expression: self.root_expression.clone(),
            path_keys: next,
        }
    }

    pub fn dom_id(&self) -> String {
        if self.path_keys.is_empty() {
            self.root_expression.clone()
        } else {
            format!("{}::{}", self.root_expression, self.path_keys.join("."))
        }
    }
}

#[derive(Clone, Debug)]
pub struct WatchExpandedNodeState {
    pub segments: Vec<WatchChildSegment>,
    pub offset: usize,
    pub limit: usize,
    pub page: Option<Result<WatchChildPage, String>>,
}

#[derive(Default)]
pub struct MemoryInspectionUi {
    pub request_id: u64,
    pub active_expression: String,
    pub view_mode: MemoryViewMode,
    pub page_size: usize,
    pub current_page_offset: i64,
    pub extra_appended_pages: usize,
    pub pages: BTreeMap<i64, Result<MemoryPageData, String>>,
    pub loading: bool,
    pub stale: bool,
    pub active_has_queried: bool,
}

impl MemoryInspectionUi {
    fn ensure_defaults(&mut self) {
        if self.active_expression.trim().is_empty() {
            self.active_expression = "0x20000000".to_owned();
        }
        if self.page_size == 0 {
            self.page_size = MEMORY_DEFAULT_PAGE_SIZE;
        }
    }
}

#[derive(Default)]
pub struct SvdInspectionUi {
    target_chip: Option<String>,
    pub t2_target_asset: Option<SvdAssetRef>,
    pub user_override_path: Option<PathBuf>,
    pub loaded_asset: Option<SvdAssetRef>,
    pub catalog: Option<Arc<SvdDeviceCatalog>>,
    pub candidates: Vec<SvdAssetRef>,
    pub loading: bool,
    pub discovering: bool,
    pub error: Option<String>,
    pub filter_query: String,
    pub expanded_peripherals: BTreeSet<String>,
    pub expanded_registers: BTreeSet<(String, String)>,
    pub cached_peripherals: BTreeMap<String, Result<SvdPeripheral, String>>,
    /// `peripheral_name -> (register_name -> Result<u64, String>)`
    pub register_values: BTreeMap<String, BTreeMap<String, Result<u64, String>>>,
    pub values_stale: bool,
    pub load_seq: u64,
    pub auto_resolve_attempted: bool,
    pub discover_cancel: Option<CancelToken>,
}

impl SvdInspectionUi {
    fn invalidate_catalog(&mut self) {
        if let Some(cancel) = self.discover_cancel.take() {
            cancel.cancel();
        }
        self.discovering = false;
        self.load_seq = self.load_seq.wrapping_add(1);
        self.loading = false;
        self.loaded_asset = None;
        self.catalog = None;
        self.error = None;
        self.auto_resolve_attempted = false;
        self.expanded_peripherals.clear();
        self.expanded_registers.clear();
        self.cached_peripherals.clear();
        self.register_values.clear();
    }

    pub(super) fn bind_target(&mut self, chip: String, asset: Option<SvdAssetRef>) {
        if self.target_chip.as_ref() != Some(&chip) || self.t2_target_asset != asset {
            self.candidates.clear();
            if self.user_override_path.is_none() {
                self.invalidate_catalog();
            } else {
                // Keep the explicit workspace file, but never replay reads on a different MCU.
                self.expanded_peripherals.clear();
                self.expanded_registers.clear();
                self.register_values.clear();
            }
        }
        self.target_chip = Some(chip);
        self.t2_target_asset = asset;
    }
}

#[derive(Default)]
pub struct FaultInspectionUi {
    pub detected_at_stop: Option<StopId>,
    pub loading: bool,
    pub stale: bool,
    pub snapshot: Option<Result<Box<FaultInspectionSnapshot>, String>>,
}

#[derive(Clone, Debug)]
pub struct LiveWatchEntryUi {
    pub expression: String,
    pub address: Option<u64>,
    pub type_name: Option<String>,
    pub last_value: Option<Result<String, String>>,
    pub changed: bool,
}

pub struct LiveWatchUi {
    pub enabled: bool,
    pub interval_ms: u64,
    pub target_running: bool,
    pub last_timestamp_ms: Option<u64>,
    pub entries: Vec<LiveWatchEntryUi>,
}

impl Default for LiveWatchUi {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_ms: DEFAULT_LIVE_WATCH_INTERVAL_MS,
            target_running: false,
            last_timestamp_ms: None,
            entries: Vec::new(),
        }
    }
}

pub struct RttInspectionUi {
    pub config: PersistedRttConfig,
    pub elf_segger_rtt_symbol: Option<ElfSymbolInfo>,
    pub status: RttStatus,
    pub hex_mode: bool,
    pub append_newline: bool,
    pub follow_scroll: bool,
    pub log_buffer: BoundedLogBuffer,
    pub pending_utf8: Vec<u8>,
    pub raw_tail: Vec<u8>,
}

impl Default for RttInspectionUi {
    fn default() -> Self {
        Self {
            config: PersistedRttConfig::default(),
            elf_segger_rtt_symbol: None,
            status: RttStatus::Stopped,
            hex_mode: false,
            append_newline: false,
            follow_scroll: true,
            log_buffer: BoundedLogBuffer::new(LogBufferLimits {
                max_lines: RTT_LOG_MAX_LINES,
                max_bytes: RTT_LOG_MAX_BYTES,
                max_chars_per_line: 512,
            }),
            pending_utf8: Vec::new(),
            raw_tail: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct InspectionEditedFlags {
    pub(super) watch: bool,
    pub(super) live_watch: bool,
    pub(super) memory: bool,
    pub(super) svd: bool,
    pub(super) rtt: bool,
}

impl InspectionEditedFlags {
    pub(super) fn any(self) -> bool {
        self.watch || self.live_watch || self.memory || self.svd || self.rtt
    }
}

pub(super) struct Inspection {
    pub(super) section: InspectionSection,
    pub(super) collapsed_groups: BTreeSet<&'static str>,
    pub(super) edited: InspectionEditedFlags,
    pub(super) frame: Option<FrameContext>,
    pub(super) overview: Option<StopOverview>,
    pub(super) locals: Option<Result<Vec<LocalVariable>, String>>,
    pub(super) expression: String,
    pub(super) value: Option<Result<String, String>>,
    pub(super) input: Option<Entity<InputState>>,

    // D2-03: Persistent Watch + Pagination + Stale Freeze
    pub(super) watch_entries: Vec<WatchEntryUi>,
    pub(super) watch_expanded: BTreeMap<WatchNodeKey, WatchExpandedNodeState>,
    pub(super) watch_stale: bool,
    pub(super) watch_input: Option<Entity<InputState>>,

    // D2-03: Stop-Point Memory Viewer
    pub(super) memory: MemoryInspectionUi,
    pub(super) memory_input: Option<Entity<InputState>>,

    // D2-04: Safe Read-Only SVD Peripherals
    pub(super) svd: SvdInspectionUi,
    pub(super) svd_filter_input: Option<Entity<InputState>>,

    // D2-05: Cortex-M HardFault Decoder
    pub(super) fault: FaultInspectionUi,

    // D2-05: Non-Halting Live Watch & SEGGER RTT
    pub(super) live_watch: LiveWatchUi,
    pub(super) live_watch_input: Option<Entity<InputState>>,
    pub(super) rtt: RttInspectionUi,
    pub(super) rtt_addr_input: Option<Entity<InputState>>,
    pub(super) rtt_send_input: Option<Entity<InputState>>,

    _subscriptions: Vec<Subscription>,
}

impl Default for Inspection {
    fn default() -> Self {
        let mut memory = MemoryInspectionUi::default();
        memory.ensure_defaults();
        Self {
            section: InspectionSection::StackWatch,
            collapsed_groups: BTreeSet::new(),
            edited: InspectionEditedFlags::default(),
            frame: None,
            overview: None,
            locals: None,
            expression: String::new(),
            value: None,
            input: None,
            watch_entries: Vec::new(),
            watch_expanded: BTreeMap::new(),
            watch_stale: false,
            watch_input: None,
            memory,
            memory_input: None,
            svd: SvdInspectionUi::default(),
            svd_filter_input: None,
            fault: FaultInspectionUi::default(),
            live_watch: LiveWatchUi::default(),
            live_watch_input: None,
            rtt: RttInspectionUi::default(),
            rtt_addr_input: None,
            rtt_send_input: None,
            _subscriptions: Vec::new(),
        }
    }
}

impl Inspection {
    /// Clears live stop/frame bindings immediately so late MI responses from an old `StopId` are dropped.
    pub(super) fn clear_stop(&mut self) {
        self.frame = None;
        self.overview = None;
        self.locals = None;
        self.value = None;
    }

    /// Freezes and grays out Watch, Memory, SVD, and Fault values when the MCU resumes running (`Running`).
    pub(super) fn freeze_for_running(&mut self) {
        self.clear_stop();
        if self.watch_entries.iter().any(|w| w.last_result.is_some()) {
            self.watch_stale = true;
        }
        if !self.memory.pages.is_empty() {
            self.memory.stale = true;
        }
        self.memory.loading = false;
        if !self.svd.register_values.is_empty() {
            self.svd.values_stale = true;
        }
        if self.fault.snapshot.is_some() {
            self.fault.stale = true;
        }
        self.fault.loading = false;
        self.fault.detected_at_stop = None;
    }

    /// Clears or invalidates session-bound target values when the debug session disconnects or ends.
    pub(super) fn clear_for_session_end(&mut self) {
        self.clear_stop();
        for entry in &mut self.watch_entries {
            entry.last_result = None;
            entry.prev_stop_value = None;
            entry.evaluated_stop = None;
            entry.changed = false;
        }
        for node in self.watch_expanded.values_mut() {
            node.page = None;
        }
        self.watch_stale = false;
        self.memory.pages.clear();
        self.memory.loading = false;
        self.memory.stale = false;
        self.svd.register_values.clear();
        self.svd.values_stale = false;
        self.fault = FaultInspectionUi::default();
        for entry in &mut self.live_watch.entries {
            entry.last_value = None;
            entry.changed = false;
        }
        self.live_watch.target_running = false;
        self.rtt.status = RttStatus::Stopped;
    }

    pub(super) fn to_persisted_state(
        &self,
        workspace_root: &Path,
    ) -> WorkspaceDebugInspectionState {
        WorkspaceDebugInspectionState {
            schema_version: pinara_engine::persistence::DEBUG_INSPECTION_STATE_SCHEMA_VERSION,
            workspace_root: strip_windows_verbatim_prefix(workspace_root),
            watch_expressions: self
                .watch_entries
                .iter()
                .map(|w| w.expression.clone())
                .collect(),
            live_watch_expressions: self
                .live_watch
                .entries
                .iter()
                .map(|e| e.expression.clone())
                .collect(),
            live_watch_interval_ms: self.live_watch.interval_ms,
            memory_expression: self.memory.active_expression.clone(),
            memory_view_mode: self.memory.view_mode.into(),
            memory_page_size: self.memory.page_size.max(MEMORY_DEFAULT_PAGE_SIZE),
            svd_override_path: self.svd.user_override_path.clone(),
            rtt_config: self.rtt.config.clone(),
        }
    }

    pub(super) fn apply_persisted_state(
        &mut self,
        persisted: WorkspaceDebugInspectionState,
    ) -> (Option<String>, Option<String>) {
        if !self.edited.watch {
            self.watch_entries = persisted
                .watch_expressions
                .into_iter()
                .map(WatchEntryUi::new)
                .collect();
            self.watch_expanded.clear();
            self.watch_stale = false;
        }

        if !self.edited.live_watch {
            self.live_watch.interval_ms = persisted.live_watch_interval_ms;
            self.live_watch.entries = persisted
                .live_watch_expressions
                .into_iter()
                .map(|expression| LiveWatchEntryUi {
                    expression,
                    address: None,
                    type_name: None,
                    last_value: None,
                    changed: false,
                })
                .collect();
        }

        let mem_sync = if !self.edited.memory {
            self.memory.active_expression = persisted.memory_expression;
            self.memory.view_mode = persisted.memory_view_mode.into();
            self.memory.page_size = persisted.memory_page_size;
            self.memory.current_page_offset = 0;
            self.memory.extra_appended_pages = 0;
            self.memory.pages.clear();
            self.memory.ensure_defaults();
            Some(self.memory.active_expression.clone())
        } else {
            None
        };

        if !self.edited.svd && self.svd.user_override_path != persisted.svd_override_path {
            self.svd.invalidate_catalog();
            self.svd.user_override_path = persisted.svd_override_path;
        }

        let rtt_sync = if !self.edited.rtt {
            self.rtt.config = persisted.rtt_config;
            Some(self.rtt.config.address_input.clone())
        } else {
            None
        };

        (mem_sync, rtt_sync)
    }
}

pub(super) fn display_value(value: &str) -> &str {
    match value {
        "<optimized out>" => tr!("devices.debug.val_optimized_out"),
        "<unavailable>" => tr!("devices.debug.val_unavailable"),
        "<uninitialized>" => tr!("devices.debug.val_uninitialized"),
        other => other,
    }
}

fn is_unavailable_placeholder(val: &str) -> bool {
    matches!(
        val.trim(),
        "<optimized out>" | "<unavailable>" | "<uninitialized>"
    )
}

impl DebugPanel {
    pub(super) fn inspect_stop(&mut self, stop: StopId) {
        self.inspection.clear_stop();
        self.inspection.fault.detected_at_stop = None;
        self.inspection.fault.loading = false;
        if let Some(tx) = &self.commands {
            let _ = tx.send(DebugCommand::InspectStop(stop));
        }
        self.inspection.svd.register_values.clear();
        self.refresh_expanded_svd_peripherals_for_stop(stop);
        self.inspect_frame(FrameContext { stop, level: 0 });
    }

    pub(super) fn inspect_frame(&mut self, frame: FrameContext) {
        let state = &mut self.inspection;
        state.frame = Some(frame);
        state.locals = None;
        state.value = None;
        if let Some(tx) = &self.commands {
            let _ = tx.send(DebugCommand::InspectFrame(frame));
            if !state.expression.is_empty() {
                let _ = tx.send(DebugCommand::Evaluate(frame, state.expression.clone()));
            }
        }
        self.request_watch_batch_for_current_frame();
        if self.inspection.section == InspectionSection::Memory
            || self.inspection.memory.active_has_queried
        {
            self.request_memory_window_for_current_frame();
        }
    }

    pub(super) fn evaluate(&mut self, expression: String) {
        let state = &mut self.inspection;
        state.value = None;
        state.expression = expression;
        if !state.expression.is_empty()
            && let (Some(tx), Some(frame)) = (&self.commands, state.frame)
        {
            let _ = tx.send(DebugCommand::Evaluate(frame, state.expression.clone()));
        }
    }

    pub(super) fn request_watch_batch_for_current_frame(&mut self) {
        let Some(frame) = self.inspection.frame else {
            return;
        };
        let Some(tx) = &self.commands else {
            return;
        };
        if !self.inspection.watch_entries.is_empty() {
            let expressions: Vec<String> = self
                .inspection
                .watch_entries
                .iter()
                .map(|w| w.expression.clone())
                .collect();
            let _ = tx.send(DebugCommand::EvaluateWatchBatch { frame, expressions });
        }
        for (key, expanded) in &mut self.inspection.watch_expanded {
            expanded.page = None;
            let _ = tx.send(DebugCommand::ExpandWatchChildren {
                frame,
                expression: key.root_expression.clone(),
                path: expanded.segments.clone(),
                offset: expanded.offset,
                limit: expanded.limit,
            });
        }
    }

    pub(super) fn request_memory_window_for_current_frame(&mut self) {
        self.inspection.memory.ensure_defaults();
        let Some(frame) = self.inspection.frame else {
            return;
        };
        let Some(tx) = &self.commands else {
            return;
        };
        let expr = self.inspection.memory.active_expression.trim().to_owned();
        if expr.is_empty() {
            return;
        }
        self.inspection.memory.active_has_queried = true;
        self.inspection.memory.request_id = self.inspection.memory.request_id.wrapping_add(1);
        self.inspection.memory.pages.clear();
        self.inspection.memory.loading = true;
        let page_size = self.inspection.memory.page_size;
        let base_off = self.inspection.memory.current_page_offset;
        let count = self.inspection.memory.extra_appended_pages + 1;
        for step in 0..count {
            let off = base_off.saturating_add((step * page_size) as i64);
            let _ = tx.send(DebugCommand::ReadMemoryPage {
                frame,
                request_id: self.inspection.memory.request_id,
                address_expr: expr.clone(),
                page_offset: off,
                length: page_size,
            });
        }
    }

    pub(super) fn refresh_expanded_svd_peripherals_for_stop(&mut self, stop: StopId) {
        let expanded: Vec<String> = self
            .inspection
            .svd
            .expanded_peripherals
            .iter()
            .cloned()
            .collect();
        for periph_name in expanded {
            self.request_safe_svd_peripheral_read(stop, &periph_name);
        }
    }

    pub(super) fn request_safe_svd_peripheral_read(&mut self, stop: StopId, peripheral_name: &str) {
        let Some(catalog) = self.inspection.svd.catalog.clone() else {
            return;
        };
        let periph_res = self
            .inspection
            .svd
            .cached_peripherals
            .entry(peripheral_name.to_owned())
            .or_insert_with(|| {
                catalog
                    .expand_peripheral(peripheral_name)
                    .map_err(|e| e.to_string())
            });
        let Ok(periph) = periph_res else {
            return;
        };
        // CRITICAL SAFETY RULE (Red Line #7):
        // Automatically read ONLY registers without readAction side effects and with readable access!
        let safe_specs: Vec<SvdRegisterReadSpec> = periph
            .safe_auto_read_registers()
            .into_iter()
            .map(|reg| SvdRegisterReadSpec {
                name: reg.name.clone(),
                address: reg.absolute_address,
                size_bits: reg.size_bits,
                has_side_effect_or_write_only: false,
                explicit_user_confirm: false,
            })
            .collect();
        if !safe_specs.is_empty()
            && let Some(tx) = &self.commands
        {
            let _ = tx.send(DebugCommand::ReadSvdRegisters {
                stop,
                catalog_seq: self.inspection.svd.load_seq,
                peripheral: peripheral_name.to_owned(),
                registers: safe_specs,
            });
        }
    }

    pub(super) fn maybe_auto_trigger_fault_on_overview(&mut self, stop: StopId) {
        let Some(overview) = &self.inspection.overview else {
            return;
        };
        let mut func_names: Vec<&str> = Vec::new();
        if let Ok(frames) = &overview.frames {
            for f in frames.iter().take(3) {
                if let Some(fn_name) = f.function.as_deref() {
                    func_names.push(fn_name);
                }
            }
        }
        let xpsr = overview.registers.as_ref().ok().and_then(|regs| {
            regs.iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("xpsr"))
                .and_then(|(_, val)| {
                    let s = val.trim();
                    s.strip_prefix("0x")
                        .or_else(|| s.strip_prefix("0X"))
                        .and_then(|h| u32::from_str_radix(h, 16).ok())
                        .or_else(|| s.parse::<u32>().ok())
                })
        });

        if is_fault_stop(func_names, xpsr) {
            self.inspection.fault.detected_at_stop = Some(stop);
            self.inspection.fault.loading = true;
            if let Some(tx) = &self.commands {
                let _ = tx.send(DebugCommand::InspectFault(stop));
            }
        }
    }

    pub(super) fn sync_live_watch_to_session(&self) {
        if let Some(tx) = &self.commands {
            let expressions = self
                .inspection
                .live_watch
                .entries
                .iter()
                .map(|e| e.expression.clone())
                .collect();
            let _ = tx.send(DebugCommand::ConfigureLiveWatch {
                enabled: self.inspection.live_watch.enabled,
                expressions,
                interval_ms: self.inspection.live_watch.interval_ms,
            });
        }
    }

    pub(super) fn apply_watch_batch(
        &mut self,
        frame: FrameContext,
        results: Vec<(String, Result<WatchEntrySnapshot, String>)>,
    ) {
        if self.inspection.frame != Some(frame) {
            return;
        }
        self.inspection.watch_stale = false;
        for (expr, res) in results {
            if let Some(entry) = self
                .inspection
                .watch_entries
                .iter_mut()
                .find(|w| w.expression == expr)
            {
                let new_val = res
                    .as_ref()
                    .ok()
                    .and_then(|s| s.value.clone())
                    .filter(|v| !is_unavailable_placeholder(v));
                let stop_advanced = entry.evaluated_stop.is_some_and(|prev| {
                    prev.session == frame.stop.session && prev.generation != frame.stop.generation
                });
                if stop_advanced {
                    entry.changed = match (&entry.prev_stop_value, &new_val) {
                        (Some(old), Some(cur)) => old != cur,
                        _ => false,
                    };
                } else if entry.evaluated_stop.is_none() {
                    entry.changed = false;
                }
                if new_val.is_some() {
                    entry.prev_stop_value = new_val;
                }
                entry.evaluated_stop = Some(frame.stop);
                entry.last_result = Some(res);
            }
        }
    }

    pub(super) fn apply_watch_children(
        &mut self,
        frame: FrameContext,
        expression: String,
        path: Vec<WatchChildSegment>,
        offset: usize,
        result: Result<WatchChildPage, String>,
    ) {
        if self.inspection.frame != Some(frame) {
            return;
        }
        let key = WatchNodeKey {
            root_expression: expression,
            path_keys: path.iter().map(|s| s.exp.clone()).collect(),
        };
        if let Some(node) = self.inspection.watch_expanded.get_mut(&key)
            && node.offset == offset
        {
            node.page = Some(result);
        }
    }

    pub(super) fn apply_memory_page(
        &mut self,
        frame: FrameContext,
        address_expr: String,
        page_offset: i64,
        result: Result<MemoryPageData, String>,
    ) {
        if self.inspection.frame != Some(frame)
            || self.inspection.memory.active_expression.trim() != address_expr.trim()
        {
            return;
        }
        self.inspection.memory.loading = false;
        self.inspection.memory.stale = false;
        self.inspection.memory.pages.insert(page_offset, result);
    }

    pub(super) fn apply_svd_registers(
        &mut self,
        stop: StopId,
        peripheral: String,
        values: Vec<(String, Result<u64, String>)>,
    ) {
        if !self.inspection.frame.is_some_and(|f| f.stop == stop) {
            return;
        }
        self.inspection.svd.values_stale = false;
        let map = self
            .inspection
            .svd
            .register_values
            .entry(peripheral)
            .or_default();
        for (reg_name, res) in values {
            map.insert(reg_name, res);
        }
    }

    pub(super) fn apply_fault_inspected(
        &mut self,
        stop: StopId,
        result: Result<Box<FaultInspectionSnapshot>, String>,
    ) {
        if !self.inspection.frame.is_some_and(|f| f.stop == stop) {
            return;
        }
        self.inspection.fault.loading = false;
        self.inspection.fault.stale = false;
        self.inspection.fault.snapshot = Some(result);
    }

    pub(super) fn apply_live_watch_samples(
        &mut self,
        timestamp_ms: u64,
        target_running: bool,
        samples: Vec<LiveWatchSample>,
    ) {
        if self.task.is_none() {
            return;
        }
        self.inspection.live_watch.last_timestamp_ms = Some(timestamp_ms);
        self.inspection.live_watch.target_running = target_running;
        for sample in samples {
            if let Some(entry) = self
                .inspection
                .live_watch
                .entries
                .iter_mut()
                .find(|e| e.expression == sample.expression)
            {
                let prev_ok = entry
                    .last_value
                    .as_ref()
                    .and_then(|r| r.as_ref().ok())
                    .cloned();
                entry.changed = match (&prev_ok, &sample.value) {
                    (Some(old), Ok(cur)) => old != cur,
                    _ => false,
                };
                if sample.address.is_some() {
                    entry.address = sample.address;
                }
                if sample.type_name.is_some() {
                    entry.type_name = sample.type_name;
                }
                entry.last_value = Some(sample.value);
            }
        }
    }

    pub(super) fn apply_rtt_data(&mut self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        let rtt = &mut self.inspection.rtt;
        let ts = pinara_engine::persistence::current_unix_ms();
        rtt.pending_utf8.extend_from_slice(chunk);
        loop {
            match std::str::from_utf8(&rtt.pending_utf8) {
                Ok(valid) => {
                    if !valid.is_empty() {
                        rtt.log_buffer.push_chunk(
                            BuildStage::Idle,
                            BuildLogStream::Stdout,
                            valid,
                            ts,
                        );
                    }
                    rtt.pending_utf8.clear();
                    break;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        let valid = std::str::from_utf8(&rtt.pending_utf8[..valid_up_to])
                            .unwrap_or_default();
                        rtt.log_buffer.push_chunk(
                            BuildStage::Idle,
                            BuildLogStream::Stdout,
                            valid,
                            ts,
                        );
                        rtt.pending_utf8.drain(..valid_up_to);
                    }
                    if let Some(error_len) = err.error_len() {
                        rtt.log_buffer.push_chunk(
                            BuildStage::Idle,
                            BuildLogStream::Stdout,
                            "\u{FFFD}",
                            ts,
                        );
                        rtt.pending_utf8.drain(..error_len);
                    } else {
                        // Incomplete trailing multi-byte sequence; wait for next RTT chunk.
                        break;
                    }
                }
            }
        }
        let tail = &mut rtt.raw_tail;
        if chunk.len() >= RTT_HEX_TAIL_MAX_BYTES {
            tail.clear();
            tail.extend_from_slice(&chunk[chunk.len() - RTT_HEX_TAIL_MAX_BYTES..]);
        } else {
            let overflow = (tail.len() + chunk.len()).saturating_sub(RTT_HEX_TAIL_MAX_BYTES);
            if overflow > 0 {
                tail.drain(..overflow);
            }
            tail.extend_from_slice(chunk);
        }
    }
}

impl PinaraWorkbench {
    /// Initializes (or refreshes) all GPUI `InputState` handles for debug inspection while
    /// preserving any already-loaded workspace Watch/Memory/SVD/Live/RTT preferences.
    pub(super) fn prepare_inspection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_inspection_inputs(window, cx);
        self.debug_panel.inspection.clear_for_session_end();
        if let Some(mem_in) = &self.debug_panel.inspection.memory_input {
            let expr = self.debug_panel.inspection.memory.active_expression.clone();
            mem_in.update(cx, |i, cx| i.set_value(expr, window, cx));
        }
        if let Some(rtt_in) = &self.debug_panel.inspection.rtt_addr_input {
            let addr = self.debug_panel.inspection.rtt.config.address_input.clone();
            rtt_in.update(cx, |i, cx| i.set_value(addr, window, cx));
        }
    }

    pub(crate) fn ensure_inspection_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.debug_panel.inspection.input.is_some()
            && self.debug_panel.inspection.watch_input.is_some()
            && self.debug_panel.inspection.memory_input.is_some()
            && self.debug_panel.inspection.svd_filter_input.is_some()
            && self.debug_panel.inspection.live_watch_input.is_some()
            && self.debug_panel.inspection.rtt_addr_input.is_some()
            && self.debug_panel.inspection.rtt_send_input.is_some()
        {
            return;
        }

        let input = cx
            .new(|cx| crate::language::input(window, cx, || tr!("devices.debug.expr_placeholder")));
        let watch_input = cx.new(|cx| {
            crate::language::input(window, cx, || tr!("devices.debug.watch_input_placeholder"))
        });
        let memory_input = cx.new(|cx| {
            let mut s = crate::language::input(window, cx, || {
                tr!("devices.debug.memory_input_placeholder")
            });
            s.set_value("0x20000000", window, cx);
            s
        });
        let svd_filter_input = cx.new(|cx| {
            crate::language::input(window, cx, || tr!("devices.debug.svd_filter_placeholder"))
        });
        let live_watch_input = cx.new(|cx| {
            crate::language::input(window, cx, || {
                tr!("devices.debug.live_watch_input_placeholder")
            })
        });
        let rtt_addr_input = cx.new(|cx| {
            let mut s =
                crate::language::input(window, cx, || tr!("devices.debug.rtt_addr_placeholder"));
            s.set_value("0x20000000", window, cx);
            s
        });
        let rtt_send_input = cx.new(|cx| {
            crate::language::input(window, cx, || tr!("devices.debug.rtt_send_placeholder"))
        });

        let sub_eval = cx.subscribe_in(&input, window, |wb, entity, event, _, cx| {
            if let InputEvent::PressEnter { .. } = event {
                wb.debug_panel
                    .evaluate(entity.read(cx).value().trim().to_owned());
                cx.notify();
            }
        });
        let sub_watch = cx.subscribe_in(&watch_input, window, |wb, entity, event, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                let raw = entity.read(cx).value().trim().to_owned();
                if !raw.is_empty() {
                    entity.update(cx, |i, cx| i.set_value(String::new(), window, cx));
                    wb.add_watch_expression(raw, cx);
                }
            }
        });
        let sub_mem = cx.subscribe_in(&memory_input, window, |wb, entity, event, _, cx| {
            if let InputEvent::PressEnter { .. } = event {
                let raw = entity.read(cx).value().trim().to_owned();
                if !raw.is_empty() {
                    wb.inspect_memory_at(raw, 0, cx);
                }
            }
        });
        let sub_svd = cx.subscribe_in(&svd_filter_input, window, |wb, entity, event, _, cx| {
            if matches!(event, InputEvent::Change | InputEvent::PressEnter { .. }) {
                let next = entity.read(cx).value().to_string();
                if wb.debug_panel.inspection.svd.filter_query != next {
                    wb.debug_panel.inspection.svd.filter_query = next;
                    cx.notify();
                }
            }
        });
        let sub_live = cx.subscribe_in(
            &live_watch_input,
            window,
            |wb, entity, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    let raw = entity.read(cx).value().trim().to_owned();
                    if !raw.is_empty() {
                        entity.update(cx, |i, cx| i.set_value(String::new(), window, cx));
                        wb.add_live_watch_expression(raw, cx);
                    }
                }
            },
        );
        let sub_rtt_addr = cx.subscribe_in(&rtt_addr_input, window, |wb, entity, event, _, cx| {
            if matches!(event, InputEvent::Change | InputEvent::PressEnter { .. }) {
                let raw = entity.read(cx).value().trim().to_owned();
                if wb.debug_panel.inspection.rtt.config.address_input != raw {
                    wb.debug_panel.inspection.rtt.config.auto_from_elf_symbol = raw.is_empty();
                    wb.debug_panel.inspection.edited.rtt = true;
                    wb.debug_panel.inspection.rtt.config.address_input = raw;
                    wb.persist_debug_inspection_state();
                }
            }
        });
        let sub_rtt_send =
            cx.subscribe_in(&rtt_send_input, window, |wb, _entity, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    wb.submit_rtt_downlink(window, cx);
                }
            });

        let state = &mut self.debug_panel.inspection;
        state.input = Some(input);
        state.watch_input = Some(watch_input);
        state.memory_input = Some(memory_input);
        state.svd_filter_input = Some(svd_filter_input);
        state.live_watch_input = Some(live_watch_input);
        state.rtt_addr_input = Some(rtt_addr_input);
        state.rtt_send_input = Some(rtt_send_input);
        state._subscriptions = vec![
            sub_eval,
            sub_watch,
            sub_mem,
            sub_svd,
            sub_live,
            sub_rtt_addr,
            sub_rtt_send,
        ];
    }

    pub(crate) fn reset_and_load_debug_inspection_for_workspace(
        &mut self,
        workspace_root: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(cancel) = self.debug_panel.inspection.svd.discover_cancel.take() {
            cancel.cancel();
        }
        let prev_mi_observer = self.debug_panel.mi_observer.take();
        self.debug_panel = DebugPanel::default();
        self.debug_panel.mi_observer = prev_mi_observer;
        self.ensure_inspection_inputs(window, cx);

        let epoch = self.workspace_epoch;
        let store = self.debug_inspection_store.clone();
        let handle = self.runtime.handle();
        let (tx, rx) = oneshot::channel();
        handle.spawn(async move {
            let res = store.load(&workspace_root).await;
            let _ = tx.send(res);
        });
        cx.spawn_in(window, async move |this, window| {
            let Ok(Ok(persisted)) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |wb, window, cx| {
                if wb.workspace_epoch != epoch {
                    return;
                }
                let had_local_edits = wb.debug_panel.inspection.edited.any();
                let (mem_sync, rtt_sync) =
                    wb.debug_panel.inspection.apply_persisted_state(persisted);
                if let (Some(mem_expr), Some(mem_in)) =
                    (mem_sync, &wb.debug_panel.inspection.memory_input)
                {
                    mem_in.update(cx, |i, cx| i.set_value(mem_expr, window, cx));
                }
                if let (Some(rtt_addr), Some(rtt_in)) =
                    (rtt_sync, &wb.debug_panel.inspection.rtt_addr_input)
                {
                    rtt_in.update(cx, |i, cx| i.set_value(rtt_addr, window, cx));
                }
                // D2-04: Never scan or parse SVD on workspace startup; only resolve on demand
                // if the user already opened the Peripherals tab or halted on a target.
                if wb.debug_panel.inspection.section == InspectionSection::Peripherals
                    || wb.debug_panel.inspection.frame.is_some()
                {
                    wb.ensure_svd_resolved_on_demand(window, cx);
                }
                if had_local_edits {
                    wb.persist_debug_inspection_state();
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn persist_debug_inspection_state(&self) {
        let Some(root) = self.workspace_root_path() else {
            return;
        };
        let snapshot = self.debug_panel.inspection.to_persisted_state(root);
        let store = self.debug_inspection_store.clone();
        let handle = self.runtime.handle();
        drop(store.save(&handle, &snapshot));
    }

    pub(super) fn probe_elf_rtt_symbol_async(
        &mut self,
        elf_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let epoch = self.workspace_epoch;
        let handle = self.runtime.handle();
        let (tx, rx) = oneshot::channel();
        handle.spawn(async move {
            let sym = tokio::fs::read(&elf_path)
                .await
                .ok()
                .and_then(|bytes| find_elf_symbol(&bytes, "_SEGGER_RTT"));
            let _ = tx.send(sym);
        });
        cx.spawn_in(window, async move |this, window| {
            let Ok(sym) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |wb, _, cx| {
                if wb.workspace_epoch == epoch {
                    wb.debug_panel.inspection.rtt.elf_segger_rtt_symbol = sym;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // =========================================================================
    // Public / Crate-Level Docking & Action Entry Points (D2-03 / D2-04 / D2-05)
    // =========================================================================

    pub fn select_debug_inspection_section(
        &mut self,
        section: InspectionSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.debug_panel.inspection.section = section;
        if section == InspectionSection::Memory
            && self.debug_panel.inspection.memory.pages.is_empty()
        {
            self.debug_panel.request_memory_window_for_current_frame();
        }
        if section == InspectionSection::Peripherals {
            self.ensure_svd_resolved_on_demand(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn invalidate_device_inspection(&mut self) {
        if self.debug_panel.stop.is_some() || self.debug_panel.has_active_session() {
            return;
        }
        let svd = &mut self.debug_panel.inspection.svd;
        svd.invalidate_catalog();
        svd.target_chip = None;
        svd.t2_target_asset = None;
        svd.candidates.clear();
    }

    pub(crate) fn ensure_svd_resolved_on_demand(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.debug_panel.stop.is_none() && !self.debug_panel.has_active_session() {
            if let Some(chip) = self.active_target_chip() {
                self.debug_panel
                    .inspection
                    .svd
                    .bind_target(chip.chip_name, chip.svd_source);
            } else if self.debug_panel.inspection.svd.target_chip.is_some() {
                self.invalidate_device_inspection();
            }
        }
        let svd = &self.debug_panel.inspection.svd;
        if svd.catalog.is_some()
            || svd.loading
            || svd.discovering
            || svd.error.is_some()
            || svd.auto_resolve_attempted
        {
            return;
        }
        self.debug_panel.inspection.svd.auto_resolve_attempted = true;
        if let Some(path) = self.debug_panel.inspection.svd.user_override_path.clone() {
            self.load_svd_asset(SvdAssetRef::local_file(path), false, window, cx);
        } else if let Some(asset) = self.debug_panel.inspection.svd.t2_target_asset.clone() {
            self.load_svd_asset(asset, false, window, cx);
        } else {
            self.auto_resolve_workspace_svd(window, cx);
        }
    }

    /// Adds a persistent Watch expression for the active workspace and evaluates it if halted.
    pub fn add_watch_expression(&mut self, expression: String, cx: &mut Context<Self>) {
        let trimmed = expression.trim();
        if trimmed.is_empty() {
            return;
        }
        self.debug_panel.inspection.edited.watch = true;
        if !self
            .debug_panel
            .inspection
            .watch_entries
            .iter()
            .any(|w| w.expression == trimmed)
        {
            let max = pinara_engine::debug::MAX_WATCH_EXPRESSIONS;
            if self.debug_panel.inspection.watch_entries.len() >= max {
                self.report_warning(tr!("devices.debug.watch_limit_reached", max = max));
                cx.notify();
                return;
            }
            self.debug_panel
                .inspection
                .watch_entries
                .push(WatchEntryUi::new(trimmed.to_owned()));
            self.persist_debug_inspection_state();
        }
        self.debug_panel.request_watch_batch_for_current_frame();
        cx.notify();
    }

    pub fn remove_watch_expression(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.debug_panel.inspection.watch_entries.len() {
            self.debug_panel.inspection.edited.watch = true;
            let removed = self.debug_panel.inspection.watch_entries.remove(ix);
            self.debug_panel
                .inspection
                .watch_expanded
                .retain(|k, _| k.root_expression != removed.expression);
            self.persist_debug_inspection_state();
            cx.notify();
        }
    }

    pub fn toggle_watch_node_expansion(
        &mut self,
        key: WatchNodeKey,
        segments: Vec<WatchChildSegment>,
        cx: &mut Context<Self>,
    ) {
        if self
            .debug_panel
            .inspection
            .watch_expanded
            .contains_key(&key)
        {
            self.debug_panel.inspection.watch_expanded.retain(|k, _| {
                !(k.root_expression == key.root_expression
                    && k.path_keys.starts_with(&key.path_keys))
            });
            cx.notify();
            return;
        }
        let limit = WATCH_DEFAULT_PAGE_SIZE;
        self.debug_panel.inspection.watch_expanded.insert(
            key.clone(),
            WatchExpandedNodeState {
                segments: segments.clone(),
                offset: 0,
                limit,
                page: None,
            },
        );
        if let (Some(frame), Some(tx)) = (
            self.debug_panel.inspection.frame,
            &self.debug_panel.commands,
        ) {
            let _ = tx.send(DebugCommand::ExpandWatchChildren {
                frame,
                expression: key.root_expression,
                path: segments,
                offset: 0,
                limit,
            });
        }
        cx.notify();
    }

    pub fn paginate_watch_node(
        &mut self,
        key: WatchNodeKey,
        delta_pages: i32,
        cx: &mut Context<Self>,
    ) {
        let Some(node) = self.debug_panel.inspection.watch_expanded.get_mut(&key) else {
            return;
        };
        let next_offset = if delta_pages >= 0 {
            node.offset
                .saturating_add((delta_pages as usize) * node.limit)
        } else {
            node.offset
                .saturating_sub((delta_pages.unsigned_abs() as usize) * node.limit)
        };
        if let Some(Ok(page)) = &node.page
            && delta_pages > 0
            && !page.has_more
        {
            return;
        }
        node.offset = next_offset;
        node.page = None;
        let segments = node.segments.clone();
        let limit = node.limit;
        if let (Some(frame), Some(tx)) = (
            self.debug_panel.inspection.frame,
            &self.debug_panel.commands,
        ) {
            let _ = tx.send(DebugCommand::ExpandWatchChildren {
                frame,
                expression: key.root_expression,
                path: segments,
                offset: next_offset,
                limit,
            });
        }
        cx.notify();
    }

    /// Queries stop-point memory starting at `address_expr` + `page_offset`.
    pub fn inspect_memory_at(
        &mut self,
        address_expr: String,
        page_offset: i64,
        cx: &mut Context<Self>,
    ) {
        let trimmed = address_expr.trim();
        if trimmed.is_empty() {
            return;
        }
        self.debug_panel.inspection.edited.memory = true;
        let mem = &mut self.debug_panel.inspection.memory;
        mem.active_expression = trimmed.to_owned();
        mem.current_page_offset = page_offset;
        mem.extra_appended_pages = 0;
        mem.pages.clear();
        mem.active_has_queried = true;
        self.persist_debug_inspection_state();
        self.debug_panel.request_memory_window_for_current_frame();
        cx.notify();
    }

    pub fn step_memory_page(&mut self, delta_pages: i64, cx: &mut Context<Self>) {
        self.debug_panel.inspection.memory.ensure_defaults();
        let step_bytes = self.debug_panel.inspection.memory.page_size as i64;
        self.debug_panel.inspection.memory.current_page_offset = self
            .debug_panel
            .inspection
            .memory
            .current_page_offset
            .saturating_add(delta_pages.saturating_mul(step_bytes));
        self.debug_panel.inspection.memory.extra_appended_pages = 0;
        self.debug_panel.inspection.memory.pages.clear();
        self.debug_panel.request_memory_window_for_current_frame();
        cx.notify();
    }

    pub fn append_next_memory_page(&mut self, cx: &mut Context<Self>) {
        self.debug_panel.inspection.memory.ensure_defaults();
        let mem = &mut self.debug_panel.inspection.memory;
        if mem.extra_appended_pages >= 15 {
            return;
        }
        mem.extra_appended_pages += 1;
        let next_off = mem
            .current_page_offset
            .saturating_add((mem.extra_appended_pages * mem.page_size) as i64);
        let expr = mem.active_expression.clone();
        let page_size = mem.page_size;
        if let (Some(frame), Some(tx)) = (
            self.debug_panel.inspection.frame,
            &self.debug_panel.commands,
        ) {
            mem.loading = true;
            let _ = tx.send(DebugCommand::ReadMemoryPage {
                frame,
                request_id: mem.request_id,
                address_expr: expr,
                page_offset: next_off,
                length: page_size,
            });
        }
        cx.notify();
    }

    pub fn set_memory_view_mode(&mut self, mode: MemoryViewMode, cx: &mut Context<Self>) {
        self.debug_panel.inspection.edited.memory = true;
        self.debug_panel.inspection.memory.view_mode = mode;
        self.persist_debug_inspection_state();
        cx.notify();
    }

    pub fn set_memory_page_size(&mut self, page_size: usize, cx: &mut Context<Self>) {
        let clamped = match page_size {
            0..=384 => 256,
            385..=768 => 512,
            _ => 1024,
        };
        if self.debug_panel.inspection.memory.page_size != clamped {
            self.debug_panel.inspection.edited.memory = true;
            self.debug_panel.inspection.memory.page_size = clamped;
            self.debug_panel.inspection.memory.extra_appended_pages = 0;
            self.debug_panel.inspection.memory.pages.clear();
            self.persist_debug_inspection_state();
            self.debug_panel.request_memory_window_for_current_frame();
            cx.notify();
        }
    }

    /// Docking entry point for T2 (`TargetChipSpec::svd_source` / CMSIS-Pack `.pdsc` SVD binding).
    /// Respects any user-selected workspace SVD override; otherwise loads `asset` asynchronously.
    #[allow(dead_code)]
    pub fn set_target_svd_asset(
        &mut self,
        asset: Option<SvdAssetRef>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.debug_panel.inspection.edited.svd = true;
        self.debug_panel.inspection.svd.t2_target_asset = asset.clone();
        self.debug_panel.inspection.svd.auto_resolve_attempted = false;
        if self.debug_panel.inspection.svd.user_override_path.is_none() {
            if let Some(asset) = asset {
                self.load_svd_asset(asset, false, window, cx);
            } else if self.debug_panel.inspection.section == InspectionSection::Peripherals
                || self.debug_panel.inspection.frame.is_some()
            {
                self.auto_resolve_workspace_svd(window, cx);
            }
        }
    }

    /// Selects and loads a local `.svd` file explicitly chosen by the user.
    pub fn select_local_svd_path(
        &mut self,
        path: PathBuf,
        persist_override: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.load_svd_asset(SvdAssetRef::local_file(path), persist_override, window, cx);
    }

    pub fn browse_local_svd_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr!("devices.debug.svd_prompt_select_file").into()),
        });
        let view = cx.entity();
        cx.spawn_in(window, async move |_, window| {
            let path = prompt.await.ok()?.ok()??.into_iter().next()?;
            let _ = window.update(|window, cx| {
                view.update(cx, |wb, cx| {
                    wb.select_local_svd_path(path, true, window, cx);
                });
            });
            Some(())
        })
        .detach();
    }

    pub fn clear_selected_svd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.debug_panel.inspection.edited.svd = true;
        let svd = &mut self.debug_panel.inspection.svd;
        svd.invalidate_catalog();
        svd.user_override_path = None;
        self.persist_debug_inspection_state();
        self.ensure_svd_resolved_on_demand(window, cx);
        cx.notify();
    }

    pub fn discover_workspace_svd_candidates(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(prev) = self.debug_panel.inspection.svd.discover_cancel.take() {
            prev.cancel();
        }
        let cancel = CancelToken::new();
        self.debug_panel.inspection.svd.discover_cancel = Some(cancel.clone());
        self.debug_panel.inspection.svd.discovering = true;
        let pending = cancel.clone();
        let epoch = self.workspace_epoch;
        let mcu_hint = self.current_mcu_svd_hint();
        let ws_root = self.workspace_root_path().map(Path::to_path_buf);
        let extra_dirs = self.tools_settings.draft_config.extra_search_dirs.clone();
        let handle = self.runtime.handle();
        let (tx, rx) = oneshot::channel();
        handle.spawn(async move {
            let found = discover_local_svd_candidates(
                mcu_hint.as_deref(),
                ws_root.as_deref(),
                &extra_dirs,
                cancel,
            )
            .await;
            let _ = tx.send(found);
        });
        cx.spawn_in(window, async move |this, window| {
            let Ok(candidates) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |wb, _, cx| {
                if wb.workspace_epoch != epoch || pending.is_cancelled() {
                    return;
                }
                let svd = &mut wb.debug_panel.inspection.svd;
                svd.discovering = false;
                // Ranked filenames are hints only. Loading requires an explicit selection.
                svd.candidates = candidates;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn auto_resolve_workspace_svd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(prev) = self.debug_panel.inspection.svd.discover_cancel.take() {
            prev.cancel();
        }
        let cancel = CancelToken::new();
        self.debug_panel.inspection.svd.discover_cancel = Some(cancel.clone());
        let pending = cancel.clone();
        let epoch = self.workspace_epoch;
        let svd = &self.debug_panel.inspection.svd;
        let override_path = svd.user_override_path.clone();
        let mut t2_asset = svd.t2_target_asset.clone();
        let mcu_hint = self.current_mcu_svd_hint();
        let pack = if override_path.is_none() && t2_asset.is_none() {
            mcu_hint
                .as_ref()
                .and_then(|chip| self.request_pack_device_spec(chip, None, None))
        } else {
            None
        };
        let timeout = self.tools_settings.single_probe_timeout();
        let requested_chip = mcu_hint.clone();
        let ws_root = self.workspace_root_path().map(Path::to_path_buf);
        let extra_dirs = self.tools_settings.draft_config.extra_search_dirs.clone();
        let handle = self.runtime.handle();
        let (tx, rx) = oneshot::channel();
        handle.spawn(async move {
            if let Some(mut lookup) = pack {
                tokio::select! {
                    result = &mut lookup => {
                        if let Ok(Ok(Some(spec))) = result {
                            t2_asset = spec.svd_asset();
                        }
                    }
                    _ = cancel.cancelled() => {
                        lookup.abort();
                        return;
                    }
                    _ = tokio::time::sleep(timeout) => {
                        lookup.abort();
                        return;
                    }
                }
            }
            let chosen = resolve_preferred_svd_asset(
                override_path,
                t2_asset,
                mcu_hint,
                ws_root,
                extra_dirs,
                cancel,
            )
            .await;
            let _ = tx.send(chosen);
        });
        cx.spawn_in(window, async move |this, window| {
            let Ok(Some(asset)) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |wb, window, cx| {
                if wb.workspace_epoch == epoch
                    && !pending.is_cancelled()
                    && wb.current_mcu_svd_hint() == requested_chip
                    && wb.debug_panel.inspection.svd.catalog.is_none()
                {
                    wb.load_svd_asset(asset, false, window, cx);
                }
            });
        })
        .detach();
    }

    fn current_mcu_svd_hint(&self) -> Option<String> {
        if self.debug_panel.stop.is_some() {
            return self.debug_panel.inspection.svd.target_chip.clone();
        }
        self.active_target_chip()
            .map(|c| c.chip_name)
            .or_else(|| self.flash_profile_id().map(str::to_owned))
    }

    pub(crate) fn load_svd_asset(
        &mut self,
        asset: SvdAssetRef,
        persist_override: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let requested_chip = self.current_mcu_svd_hint();
        let svd = &mut self.debug_panel.inspection.svd;
        svd.invalidate_catalog();
        let seq = svd.load_seq;
        svd.loading = true;
        if persist_override {
            self.debug_panel.inspection.edited.svd = true;
            self.debug_panel.inspection.svd.user_override_path = Some(asset.path.clone());
            self.persist_debug_inspection_state();
        }
        let epoch = self.workspace_epoch;
        let handle = self.runtime.handle();
        let (tx, rx) = oneshot::channel();
        handle.spawn(async move {
            let res = load_svd_catalog(asset).await;
            let _ = tx.send(res);
        });
        cx.spawn_in(window, async move |this, window| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |wb, _, cx| {
                if wb.workspace_epoch != epoch || wb.debug_panel.inspection.svd.load_seq != seq {
                    return;
                }
                if wb.current_mcu_svd_hint() != requested_chip {
                    wb.debug_panel.inspection.svd.invalidate_catalog();
                    cx.notify();
                    return;
                }
                let svd = &mut wb.debug_panel.inspection.svd;
                svd.loading = false;
                match result {
                    Ok(loaded) => {
                        svd.loaded_asset = Some(loaded.asset);
                        svd.catalog = Some(loaded.catalog);
                        svd.error = None;
                    }
                    Err(err) => {
                        svd.loaded_asset = None;
                        svd.catalog = None;
                        wb.notices.error(err.clone());
                        svd.error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn toggle_svd_peripheral(&mut self, peripheral_name: String, cx: &mut Context<Self>) {
        if self
            .debug_panel
            .inspection
            .svd
            .expanded_peripherals
            .remove(&peripheral_name)
        {
            cx.notify();
            return;
        }
        if let Some(catalog) = self.debug_panel.inspection.svd.catalog.clone() {
            self.debug_panel
                .inspection
                .svd
                .cached_peripherals
                .entry(peripheral_name.clone())
                .or_insert_with(|| {
                    catalog
                        .expand_peripheral(&peripheral_name)
                        .map_err(|e| e.to_string())
                });
        }
        self.debug_panel
            .inspection
            .svd
            .expanded_peripherals
            .insert(peripheral_name.clone());
        if let Some(frame) = self.debug_panel.inspection.frame {
            self.debug_panel
                .request_safe_svd_peripheral_read(frame.stop, &peripheral_name);
        }
        cx.notify();
    }

    pub fn toggle_svd_register_fields(
        &mut self,
        peripheral_name: String,
        register_name: String,
        cx: &mut Context<Self>,
    ) {
        let key = (peripheral_name, register_name);
        if !self
            .debug_panel
            .inspection
            .svd
            .expanded_registers
            .remove(&key)
        {
            self.debug_panel
                .inspection
                .svd
                .expanded_registers
                .insert(key);
        }
        cx.notify();
    }

    /// Explicitly reads ONE SVD register (including `readAction` side-effect or `write-only` registers)
    /// when the user deliberately clicks the row's "Read Once" action.
    pub fn read_svd_register_explicit(
        &mut self,
        peripheral_name: String,
        register_name: String,
        cx: &mut Context<Self>,
    ) {
        let Some(frame) = self.debug_panel.inspection.frame else {
            return;
        };
        let Some(Ok(periph)) = self
            .debug_panel
            .inspection
            .svd
            .cached_peripherals
            .get(&peripheral_name)
        else {
            return;
        };
        let Some(reg) = periph.registers.iter().find(|r| r.name == register_name) else {
            return;
        };
        let spec = SvdRegisterReadSpec {
            name: reg.name.clone(),
            address: reg.absolute_address,
            size_bits: reg.size_bits,
            has_side_effect_or_write_only: reg.read_safety() != SvdReadSafety::SafeAutoRead,
            explicit_user_confirm: true,
        };
        if let Some(tx) = &self.debug_panel.commands {
            let _ = tx.send(DebugCommand::ReadSvdRegisters {
                stop: frame.stop,
                catalog_seq: self.debug_panel.inspection.svd.load_seq,
                peripheral: peripheral_name,
                registers: vec![spec],
            });
        }
        cx.notify();
    }

    /// Requests a manual or immediate Cortex-M SCB Fault & stacked exception frame inspection.
    pub fn trigger_fault_inspection(&mut self, cx: &mut Context<Self>) {
        if let (Some(frame), Some(tx)) = (
            self.debug_panel.inspection.frame,
            &self.debug_panel.commands,
        ) {
            self.debug_panel.inspection.fault.loading = true;
            let _ = tx.send(DebugCommand::InspectFault(frame.stop));
            cx.notify();
        }
    }

    pub fn add_live_watch_expression(&mut self, expression: String, cx: &mut Context<Self>) {
        let trimmed = expression.trim();
        if trimmed.is_empty() || self.debug_panel.inspection.live_watch.entries.len() >= 16 {
            return;
        }
        if !self
            .debug_panel
            .inspection
            .live_watch
            .entries
            .iter()
            .any(|e| e.expression == trimmed)
        {
            self.debug_panel.inspection.edited.live_watch = true;
            self.debug_panel
                .inspection
                .live_watch
                .entries
                .push(LiveWatchEntryUi {
                    expression: trimmed.to_owned(),
                    address: None,
                    type_name: None,
                    last_value: None,
                    changed: false,
                });
            self.persist_debug_inspection_state();
            self.debug_panel.sync_live_watch_to_session();
            cx.notify();
        }
    }

    pub fn remove_live_watch_expression(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.debug_panel.inspection.live_watch.entries.len() {
            self.debug_panel.inspection.edited.live_watch = true;
            self.debug_panel.inspection.live_watch.entries.remove(ix);
            self.persist_debug_inspection_state();
            self.debug_panel.sync_live_watch_to_session();
            cx.notify();
        }
    }

    pub fn toggle_live_watch_sampling(&mut self, cx: &mut Context<Self>) {
        self.debug_panel.inspection.live_watch.enabled =
            !self.debug_panel.inspection.live_watch.enabled;
        self.debug_panel.sync_live_watch_to_session();
        cx.notify();
    }

    pub fn set_live_watch_interval_ms(&mut self, interval_ms: u64, cx: &mut Context<Self>) {
        self.debug_panel.inspection.edited.live_watch = true;
        self.debug_panel.inspection.live_watch.interval_ms = interval_ms.clamp(100, 2_000);
        self.persist_debug_inspection_state();
        self.debug_panel.sync_live_watch_to_session();
        cx.notify();
    }

    pub fn toggle_debug_rtt(&mut self, cx: &mut Context<Self>) {
        let Some(tx) = &self.debug_panel.commands else {
            return;
        };
        if matches!(
            self.debug_panel.inspection.rtt.status,
            RttStatus::Running { .. } | RttStatus::Starting
        ) {
            let _ = tx.send(DebugCommand::StopRtt);
            cx.notify();
            return;
        }
        let rtt = &self.debug_panel.inspection.rtt;
        let address = if rtt.config.auto_from_elf_symbol {
            0
        } else {
            let raw = rtt.config.address_input.trim();
            let Some(address) = raw
                .strip_prefix("0x")
                .or_else(|| raw.strip_prefix("0X"))
                .map_or_else(|| raw.parse::<u64>(), |h| u64::from_str_radix(h, 16))
                .ok()
            else {
                self.report_warning(tr!("devices.debug.rtt_invalid_manual_address", input = raw));
                cx.notify();
                return;
            };
            address
        };
        let _ = tx.send(DebugCommand::StartRtt(RttSessionConfig {
            prefer_elf_symbol: rtt.config.auto_from_elf_symbol,
            address,
            size: rtt.config.search_size_bytes.max(64),
            control_block_id: "SEGGER RTT".to_owned(),
            channel: rtt.config.channel,
            polling_interval_ms: rtt.config.polling_interval_ms.max(5),
        }));
        cx.notify();
    }

    pub fn clear_debug_rtt_output(&mut self, cx: &mut Context<Self>) {
        self.debug_panel.inspection.rtt.log_buffer.clear();
        self.debug_panel.inspection.rtt.pending_utf8.clear();
        self.debug_panel.inspection.rtt.raw_tail.clear();
        cx.notify();
    }

    pub fn send_debug_rtt_bytes(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if bytes.is_empty() {
            return;
        }
        if let Some(tx) = &self.debug_panel.commands {
            let _ = tx.send(DebugCommand::WriteRtt(bytes));
        }
        cx.notify();
    }

    pub(super) fn submit_rtt_downlink(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.debug_panel.inspection.rtt_send_input.clone() else {
            return;
        };
        let text = input.read(cx).value().to_string();
        if text.is_empty() {
            return;
        }
        let bytes = if self.debug_panel.inspection.rtt.hex_mode {
            match parse_rtt_hex_payload(&text) {
                Ok(parsed) if !parsed.is_empty() => parsed,
                Ok(_) => return,
                Err(err) => {
                    self.report_warning(tr!("devices.debug.rtt_invalid_hex_payload", detail = err));
                    cx.notify();
                    return;
                }
            }
        } else {
            let mut b = text.into_bytes();
            if self.debug_panel.inspection.rtt.append_newline {
                b.push(b'\n');
            }
            b
        };
        input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        self.send_debug_rtt_bytes(bytes, cx);
    }
}

fn parse_rtt_hex_payload(raw: &str) -> Result<Vec<u8>, String> {
    let mut cleaned = String::with_capacity(raw.len());
    for token in raw.split(|c: char| c.is_ascii_whitespace() || c == ',' || c == ';') {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            continue;
        }
        let hex = trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
            .unwrap_or(trimmed);
        if hex.is_empty() || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(trimmed.to_owned());
        }
        if !hex.len().is_multiple_of(2) {
            cleaned.push('0');
        }
        cleaned.push_str(hex);
    }
    let mut out = Vec::with_capacity(cleaned.len() / 2);
    let bytes = cleaned.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        let pair = std::str::from_utf8(&bytes[i..i + 2]).map_err(|e| e.to_string())?;
        let val = u8::from_str_radix(pair, 16).map_err(|_| pair.to_owned())?;
        out.push(val);
        i += 2;
    }
    Ok(out)
}
