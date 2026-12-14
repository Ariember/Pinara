use crate::editor::DebugMarker;
use gpui_kit::base::Disableable as _;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, Context, FontWeight, IntoElement, ParentElement as _, Styled as _, Task, Window,
    div, px,
};
use gpui_kit::{InteractiveElement as _, StatefulInteractiveElement as _, relative, rems};
use pinara_core::{
    BuildArtifact, ColumnUnit, DebugUnavailableReason, DocumentId, FilePathKey,
    SerialDeviceConflictTarget, TaskId, ToolKind, WorkflowRunId, format_memory_bytes, tr,
};
use pinara_engine::cmake::esp_idf::EspIdf;
use pinara_engine::debug::{
    BoundBreakpoint, BreakpointCommand, BreakpointEdit, DebugCommand, DebugControls, DebugEvent,
    FrameContext, RunAction, SourceLine, StackFrame,
};
use pinara_engine::debug::{
    DebugMode, DebugState, RoutedDebugRequest, StopPolicy,
    run_routed_interactive_debug_session_with_mi_observer,
};
use pinara_engine::process::CancelToken;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, atomic::Ordering};
use tokio::sync::{mpsc, oneshot};

use super::PinaraWorkbench;
use super::flash::probes::PendingProbeAction;
use super::serial::{SerialReleaseError, SuspendedSerialLease, await_serial_release};
use crate::icons::PinaraIcon;
use crate::panels::build_output::ResultsTab;
use crate::ui::{self, Tag};
use pinara_core::{DeviceBackendKind, DeviceBackendRouter, DeviceOperationKind, SupportTier};
use pinara_engine::flash::ProbeResolution;
mod inspection;
use inspection::Inspection;

/// Shared stop handle wired into both `DebugPanel` and any active top-bar `WorkflowRunId`
/// so user Stop, mid-run target switch, or workspace teardown aborts pre-connect serial waits
/// and launching GDB/OpenOCD sessions immediately (`W2-01` / Item 1).
#[derive(Clone)]
pub(in crate::app) struct DebugStopHandle {
    launch_cancel: CancelToken,
    stop_tx: Arc<Mutex<Option<oneshot::Sender<StopPolicy>>>>,
}

impl DebugStopHandle {
    fn new(launch_cancel: CancelToken, tx: oneshot::Sender<StopPolicy>) -> Self {
        Self {
            launch_cancel,
            stop_tx: Arc::new(Mutex::new(Some(tx))),
        }
    }

    pub(in crate::app) fn stop_default(&self) {
        self.launch_cancel.cancel();
        if let Ok(mut guard) = self.stop_tx.lock() {
            guard.take();
        }
    }

    fn send(&self, policy: StopPolicy) {
        self.launch_cancel.cancel();
        if let Ok(mut guard) = self.stop_tx.lock()
            && let Some(tx) = guard.take()
        {
            let _ = tx.send(policy);
        }
    }

    fn is_some(&self) -> bool {
        self.stop_tx.lock().is_ok_and(|g| g.is_some())
    }
}

pub(super) struct EspWorkflowDebugLaunch {
    pub(super) run_id: WorkflowRunId,
    pub(super) artifact_id: String,
    pub(super) tab_id: u64,
    pub(super) _timeout_task: Task<()>,
}

#[derive(Default)]
pub(super) struct DebugPanel {
    stop: Option<DebugStopHandle>,
    task: Option<Task<()>>,
    status: String,
    snapshot: Option<Box<BuildArtifact>>,
    details_expanded: bool,
    verification: Verification,
    latest_source_change: Option<(PathBuf, u64)>,
    closing: bool,
    state: Option<DebugState>,
    commands: Option<mpsc::UnboundedSender<DebugCommand>>,
    pending: bool,
    breakpoints: Vec<Breakpoint>,
    stopped: Option<SourceLine>,
    reason: String,
    navigate_on_open: Option<SourceLine>,
    inspection: Inspection,
    inspection_collapsed: bool,
    mi_observer: Option<mpsc::UnboundedSender<String>>,
    error: String,
    suspended_serial: Option<SuspendedSerialLease>,
    requested_entry_stop: Option<String>,
    pub(super) workflow_launch: Option<(WorkflowRunId, String)>,
    esp_workflow_launch: Option<EspWorkflowDebugLaunch>,
}

impl Drop for DebugPanel {
    fn drop(&mut self) {
        self.stop_default();
        self.esp_workflow_launch = None;
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Verification {
    #[default]
    Unverified,
    Unknown,
    Passed,
}

impl Verification {
    fn label(self) -> &'static str {
        match self {
            Self::Unverified => tr!("devices.debug.verify_not_verified"),
            Self::Unknown => tr!("devices.debug.verify_unknown"),
            Self::Passed => tr!("devices.debug.verify_passed"),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Breakpoint {
    requested: SourceLine,
    enabled: bool,
    bound: Option<BoundBreakpoint>,
    error: Option<String>,
}

impl Breakpoint {
    pub(super) fn location(&self) -> &SourceLine {
        self.bound.as_ref().map_or(&self.requested, |b| &b.actual)
    }

    pub(super) fn is_bound(&self) -> bool {
        self.bound.is_some()
    }

    pub(super) fn requested(&self) -> &SourceLine {
        &self.requested
    }

    pub(super) fn status(&self, root: Option<&Path>) -> String {
        if let Some(err) = &self.error {
            tr!("devices.debug.bp_failed", error = err.as_str())
        } else if let Some(b) = &self.bound {
            if b.actual == self.requested {
                tr!("devices.debug.bp_bound_here", number = b.number)
            } else {
                tr!(
                    "devices.debug.bp_bound",
                    number = b.number,
                    path = root
                        .and_then(|p| super::tree_relative_path(&b.actual.path, p))
                        .unwrap_or(&b.actual.path)
                        .display(),
                    line = b.actual.line
                )
            }
        } else if self.enabled {
            tr!("devices.debug.bp_unbound").into()
        } else {
            tr!("devices.debug.bp_disabled").into()
        }
    }
}

/// Only the stop and source breakpoints needed by the graph. No register or watch data.
#[derive(Default)]
pub(super) struct GraphDebug {
    pub current: Option<FrameContext>,
    pub thread_id: Option<String>,
    pub frames: Vec<StackFrame>,
    pub loading: bool,
    pub error: Option<String>,
    pub breakpoints: Vec<Breakpoint>,
    pub source_changed: bool,
}

impl GraphDebug {
    pub(super) fn current_source(&self) -> Option<&SourceLine> {
        let level = self.current?.level;
        self.frames
            .iter()
            .find(|f| f.level == level)?
            .source
            .as_ref()
    }
}

impl DebugPanel {
    pub(super) fn has_active_session(&self) -> bool {
        self.task.is_some()
    }

    pub(super) fn record_source_change(&mut self, path: &Path, observed_at: u64) {
        if self
            .latest_source_change
            .as_ref()
            .is_none_or(|(_, t)| observed_at >= *t)
        {
            self.latest_source_change = Some((path.to_owned(), observed_at));
        }
    }

    fn clear_bindings(&mut self) {
        for bp in &mut self.breakpoints {
            bp.bound = None;
            bp.error = None;
        }
        self.pending = false;
        self.error.clear();
    }

    fn halted(&self) -> bool {
        matches!(
            self.state,
            Some(DebugState::Halted | DebugState::EntryUnavailable)
        )
    }

    fn can_edit(&self) -> bool {
        self.task.is_none()
            || (self.halted()
                && self.stop.as_ref().is_some_and(DebugStopHandle::is_some)
                && !self.pending)
    }

    fn send(&mut self, cmd: DebugCommand) {
        if !self.pending
            && self
                .commands
                .as_ref()
                .is_some_and(|tx| tx.send(cmd).is_ok())
        {
            self.pending = true;
            self.error.clear();
        }
    }

    pub(super) fn stop_default(&mut self) {
        self.inspection.clear_for_session_end();
        if let Some(stop) = self.stop.take() {
            stop.stop_default();
        }
    }

    pub(super) fn stop_before_close(&mut self) -> bool {
        if self.task.is_none() {
            return false;
        }
        self.closing = true;
        self.stop_default();
        true
    }

    fn stop(&mut self, policy: StopPolicy) {
        self.inspection.clear_for_session_end();
        if let Some(stop) = self.stop.take() {
            stop.send(policy);
        }
    }
    #[cfg(test)]
    pub(in crate::app) fn test_state(&self) -> Option<DebugState> {
        self.state
    }

    #[cfg(test)]
    pub(in crate::app) fn test_error(&self) -> &str {
        &self.error
    }

    #[cfg(test)]
    pub(in crate::app) fn test_stop(&mut self, policy: StopPolicy) {
        self.stop(policy);
    }
}

impl PinaraWorkbench {
    pub(super) fn graph_debug(&self) -> GraphDebug {
        let panel = &self.debug_panel;
        let mut data = GraphDebug {
            current: panel.inspection.frame.filter(|_| panel.halted()),
            breakpoints: panel.breakpoints.clone(),
            ..GraphDebug::default()
        };
        // Bound breakpoint locations still refer to the running image after resume.
        if data.current.is_some() || panel.breakpoints.iter().any(Breakpoint::is_bound) {
            data.source_changed = panel.snapshot.as_ref().is_some_and(|artifact| {
                self.changed_debug_source(artifact).is_some()
                    || self
                        .active_build_target_identity()
                        .is_some_and(|target| !artifact.matches_target_identity(&target))
            });
        }
        if data.current.is_none() {
            return data;
        }
        if let Some(overview) = &panel.inspection.overview {
            data.thread_id.clone_from(&overview.thread_id);
            match &overview.frames {
                Ok(frames) => data.frames.clone_from(frames),
                Err(error) => data.error = Some(error.clone()),
            }
        } else {
            data.loading = true;
        }
        // *stopped can provide a location before the stack is available, or
        // when unwinding failed. It only describes the innermost frame.
        if let Some(source) = &panel.stopped {
            if let Some(top) = data.frames.iter_mut().find(|f| f.level == 0) {
                top.source.get_or_insert_with(|| source.clone());
            } else if data.frames.is_empty() {
                data.frames.push(StackFrame {
                    level: 0,
                    function: None,
                    address: None,
                    source: Some(source.clone()),
                });
            }
        }
        data
    }

    pub(super) fn select_graph_frame(
        &mut self,
        frame: FrameContext,
        cx: &mut Context<Self>,
    ) -> Option<GraphDebug> {
        let panel = &mut self.debug_panel;
        if !panel.halted() || panel.inspection.frame?.stop != frame.stop {
            return None;
        }
        if panel.inspection.frame != Some(frame) {
            if !panel
                .inspection
                .overview
                .as_ref()?
                .frames
                .as_ref()
                .ok()?
                .iter()
                .any(|f| f.level == frame.level)
            {
                return None;
            }
            panel.inspect_frame(frame);
            cx.notify();
        }
        Some(self.graph_debug())
    }

    fn changed_debug_source(&self, artifact: &BuildArtifact) -> Option<&Path> {
        if let Some((path, observed_at)) = &self.debug_panel.latest_source_change
            && *observed_at > artifact.build_started_at_ms
        {
            return Some(path);
        }
        self.tabs
            .values()
            .find(|tab| {
                let path = &tab.meta.path;
                tab.meta.is_dirty()
                    && !tab.meta.is_untitled
                    && pinara_engine::watcher::is_firmware_source(path)
                    && self.is_path_in_workspace(path)
                    && !self.is_path_in_active_build_dir(path)
            })
            .map(|tab| tab.meta.path.as_path())
    }

    fn rebuilt_debug_artifact(&self) -> Option<&BuildArtifact> {
        let active = self.debug_panel.snapshot.as_ref()?;
        self.build_panel
            .last_successful_build
            .as_ref()?
            .artifact
            .as_ref()
            .filter(|built| built.artifact_id != active.artifact_id)
    }

    fn debug_source_notice(&self, artifact: &BuildArtifact) -> Option<String> {
        let path = self.changed_debug_source(artifact)?;
        Some(tr!(
            "devices.debug.source_changed_notice",
            path = path
                .strip_prefix(&artifact.workspace_root)
                .unwrap_or(path)
                .display()
        ))
    }

    fn current_debug_line(&self, cx: &Context<Self>) -> Option<SourceLine> {
        let tab = self.active_tab()?;
        (!tab.meta.is_untitled && self.is_path_in_workspace(&tab.meta.path)).then(|| SourceLine {
            path: pinara_core::strip_windows_verbatim_prefix(&tab.meta.path),
            line: tab.editor.cursor_position(cx).line + 1,
        })
    }

    pub(super) fn toggle_source_breakpoint(&mut self, cx: &mut Context<Self>) {
        if let Some(requested) = self.current_debug_line(cx) {
            self.toggle_breakpoint(requested, cx);
        }
    }

    pub(super) fn on_breakpoint_gutter(
        &mut self,
        event: &gpui_kit::MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        use gpui_kit::base::input::{GutterColumn, InputHitArea};
        let Some(tab) = self.active_tab() else {
            return;
        };
        if event.button != gpui_kit::MouseButton::Left
            || tab.meta.is_untitled
            || !self.is_path_in_workspace(&tab.meta.path)
        {
            return;
        }
        let Some(hit) = tab.editor.entity().read(cx).hit_test(event.position) else {
            return;
        };
        if let Some(row) = hit.row
            && !hit.spacer
            && matches!(
                hit.area,
                InputHitArea::Gutter {
                    column: Some(GutterColumn::Icons),
                    ..
                }
            )
        {
            let requested = SourceLine {
                path: pinara_core::strip_windows_verbatim_prefix(&tab.meta.path),
                line: row as u32 + 1,
            };
            self.toggle_breakpoint(requested, cx);
            cx.stop_propagation();
        }
    }

    fn toggle_breakpoint(&mut self, requested: SourceLine, cx: &mut Context<Self>) {
        if !self.debug_panel.can_edit() {
            self.report_warning(tr!("devices.debug.pause_target_first").into());
            cx.notify();
            return;
        }
        let key = FilePathKey::from_path(&requested.path);
        let matches = |loc: &SourceLine| {
            loc.line == requested.line && FilePathKey::from_path(&loc.path) == key
        };
        let breakpoints = &self.debug_panel.breakpoints;
        let existing = breakpoints
            .iter()
            .position(|b| matches(&b.requested))
            .or_else(|| {
                breakpoints
                    .iter()
                    .position(|b| b.bound.as_ref().is_some_and(|b| matches(&b.actual)))
            });
        if let Some(ix) = existing {
            self.edit_breakpoint(ix, BreakpointEdit::Remove, cx);
        } else {
            let ix = self.debug_panel.breakpoints.len();
            self.debug_panel.breakpoints.push(Breakpoint {
                requested,
                enabled: true,
                bound: None,
                error: None,
            });
            self.edit_breakpoint(ix, BreakpointEdit::Bind, cx);
        }
    }

    fn edit_breakpoint(&mut self, ix: usize, edit: BreakpointEdit, cx: &mut Context<Self>) {
        let panel = &mut self.debug_panel;
        if !panel.can_edit() {
            return;
        }
        let Some(bp) = panel.breakpoints.get_mut(ix) else {
            return;
        };
        if panel.commands.is_some() {
            let cmd = BreakpointCommand {
                requested: bp.requested.clone(),
                edit,
                number: bp.bound.as_ref().map(|b| b.number),
            };
            panel.send(DebugCommand::Breakpoint(cmd));
        } else if edit == BreakpointEdit::Remove {
            panel.breakpoints.remove(ix);
        } else {
            bp.enabled = edit == BreakpointEdit::Bind;
            bp.error = None;
        }
        self.refresh_debug_rows(cx);
        self.sync_graph_debug(cx);
        cx.notify();
    }

    pub(super) fn refresh_debug_rows(&mut self, cx: &mut Context<Self>) {
        for id in self.tabs.keys().copied().collect::<Vec<_>>() {
            self.sync_debug_rows(id, cx);
        }
    }

    pub(super) fn sync_debug_rows(&mut self, id: DocumentId, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(&id) else {
            return;
        };
        let mut rows = Vec::new();
        for b in &self.debug_panel.breakpoints {
            let loc = b.location();
            let marker = if b.bound.is_some() {
                DebugMarker::Bound
            } else {
                DebugMarker::Requested
            };
            if FilePathKey::from_path(&loc.path) == tab.meta.path_key {
                rows.push(((loc.line - 1) as usize, marker));
            }
        }
        if let Some(loc) = &self.debug_panel.stopped
            && FilePathKey::from_path(&loc.path) == tab.meta.path_key
        {
            rows.push(((loc.line - 1) as usize, DebugMarker::Stopped));
        }
        tab.editor.set_debug_rows(rows, cx);
    }

    pub(super) fn finish_debug_navigation(
        &mut self,
        id: DocumentId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let panel = &mut self.debug_panel;
        let Some(loc) = &panel.navigate_on_open else {
            return false;
        };
        let Some(tab) = self.tabs.get(&id) else {
            return false;
        };
        if FilePathKey::from_path(&loc.path) != tab.meta.path_key {
            return false;
        }
        tab.editor
            .jump_to_line_column(loc.line, None, ColumnUnit::Display, window, cx);
        panel.navigate_on_open = None;
        true
    }

    pub(super) fn can_navigate_debug_source(&self, loc: &SourceLine) -> bool {
        self.is_path_in_workspace(&loc.path)
            && !loc
                .path
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
    }

    pub(super) fn navigate_debug_source(
        &mut self,
        source: Option<SourceLine>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.debug_panel.navigate_on_open = None;
        if let Some(loc) = source
            && self.can_navigate_debug_source(&loc)
        {
            let id = self.tab_strip.find_by_path(&loc.path);
            let path = loc.path.clone();
            self.debug_panel.navigate_on_open = Some(loc);
            if let Some(id) = id {
                self.activate_tab(id, window, cx);
                self.finish_debug_navigation(id, window, cx);
            } else {
                self.open_path(path, window, cx);
            }
        }
    }

    fn apply_debug_event(
        &mut self,
        event: DebugEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let graph_changed = matches!(
            event,
            DebugEvent::State(_)
                | DebugEvent::Stopped { .. }
                | DebugEvent::Overview(..)
                | DebugEvent::Breakpoint(..)
        );
        let panel = &mut self.debug_panel;
        match event {
            DebugEvent::State(state) => {
                // The engine still reports cleanup progress after losing the target.
                if panel.state == Some(DebugState::Disconnected)
                    && matches!(state, DebugState::Stopping | DebugState::Idle)
                {
                    return;
                }
                panel.state = Some(state);
                panel.status = state.label().into();
                if state == DebugState::Verified {
                    panel.verification = Verification::Passed;
                    self.notices.success(panel.verification.label().into());
                }
                if !panel.halted() {
                    panel.stopped = None;
                    panel.reason.clear();
                    panel.navigate_on_open = None;
                    if matches!(
                        state,
                        DebugState::Disconnected | DebugState::Idle | DebugState::Failed
                    ) {
                        panel.inspection.clear_for_session_end();
                    } else {
                        panel.inspection.freeze_for_running();
                    }
                }
                if matches!(
                    state,
                    DebugState::Disconnected | DebugState::Idle | DebugState::Failed
                ) {
                    panel.clear_bindings();
                }
                if panel.requested_entry_stop.is_some() {
                    if state == DebugState::EntryUnavailable {
                        let sym = panel
                            .requested_entry_stop
                            .clone()
                            .unwrap_or_else(|| "main".to_string());
                        let lease = panel.suspended_serial.take();
                        let wf = panel.workflow_launch.take();
                        if let Some(lease) = lease {
                            self.resume_suspended_serial(&lease, cx);
                        }
                        if let Some((run_id, art_id)) = wf {
                            let err = tr!(
                                "workbench.workflow.err_debug_entry_unavailable",
                                symbol = &sym,
                                detail = DebugState::EntryUnavailable.label()
                            );
                            self.on_workflow_debug_launch_settled(run_id, art_id, Err(err), cx);
                        }
                    }
                } else if matches!(
                    state,
                    DebugState::Halted | DebugState::Running | DebugState::EntryUnavailable
                ) {
                    let lease = panel.suspended_serial.take();
                    let wf = (state != DebugState::EntryUnavailable)
                        .then(|| panel.workflow_launch.take())
                        .flatten();
                    if let Some(lease) = lease {
                        self.resume_suspended_serial(&lease, cx);
                    }
                    if let Some((run_id, art_id)) = wf {
                        self.on_workflow_debug_launch_settled(run_id, art_id, Ok(()), cx);
                    }
                }
            }
            DebugEvent::EntryReached => {
                let lease = panel.suspended_serial.take();
                let wf = panel.workflow_launch.take();
                if let Some(lease) = lease {
                    self.resume_suspended_serial(&lease, cx);
                }
                if let Some((run_id, art_id)) = wf {
                    self.on_workflow_debug_launch_settled(run_id, art_id, Ok(()), cx);
                }
            }
            DebugEvent::Stopped {
                stop,
                reason,
                source,
            } => {
                panel.reason = reason.clone();
                panel.stopped = source.clone();
                let has_live_stop = panel.stop.as_ref().is_some_and(DebugStopHandle::is_some);
                let unexpected_non_bkpt_stop = panel.requested_entry_stop.is_some()
                    && panel.workflow_launch.is_some()
                    && panel.state == Some(DebugState::Halted)
                    && !reason.is_empty()
                    && reason != "breakpoint-hit";
                let lease_to_resume = if panel.state == Some(DebugState::Halted) {
                    panel.suspended_serial.take()
                } else {
                    None
                };
                let failed_wf = if unexpected_non_bkpt_stop {
                    panel
                        .workflow_launch
                        .take()
                        .map(|(id, art)| (id, art, reason))
                } else {
                    None
                };
                if has_live_stop {
                    panel.inspect_stop(stop);
                    self.ensure_svd_resolved_on_demand(window, cx);
                    if !self.is_code_graph_open() {
                        self.navigate_debug_source(source, window, cx);
                    }
                }
                if let Some(lease) = lease_to_resume {
                    self.resume_suspended_serial(&lease, cx);
                }
                if let Some((run_id, art_id, fault_reason)) = failed_wf {
                    self.on_workflow_debug_launch_settled(run_id, art_id, Err(fault_reason), cx);
                }
            }
            DebugEvent::Overview(stop, result) => {
                if panel.inspection.frame.is_some_and(|f| f.stop == stop) {
                    panel.inspection.overview = Some(result);
                    panel.maybe_auto_trigger_fault_on_overview(stop);
                }
            }
            DebugEvent::Locals(frame, result) => {
                if panel.inspection.frame == Some(frame) {
                    panel.inspection.locals = Some(result);
                }
            }
            DebugEvent::Evaluated(frame, expression, result) => {
                if panel.inspection.frame == Some(frame)
                    && panel.inspection.expression == expression
                {
                    panel.inspection.value = Some(result);
                }
            }
            DebugEvent::WatchBatchEvaluated { frame, results } => {
                panel.apply_watch_batch(frame, results);
            }
            DebugEvent::WatchChildrenLoaded {
                frame,
                expression,
                path,
                offset,
                result,
            } => {
                panel.apply_watch_children(frame, expression, path, offset, result);
            }
            DebugEvent::MemoryPageLoaded {
                request_id,
                length,
                frame,
                address_expr,
                page_offset,
                result,
            } => {
                if request_id == panel.inspection.memory.request_id
                    && length == panel.inspection.memory.page_size
                {
                    panel.apply_memory_page(frame, address_expr, page_offset, result);
                }
            }
            DebugEvent::SvdRegistersLoaded {
                catalog_seq,
                stop,
                peripheral,
                values,
            } => {
                if catalog_seq == panel.inspection.svd.load_seq
                    && panel
                        .inspection
                        .svd
                        .expanded_peripherals
                        .contains(&peripheral)
                {
                    panel.apply_svd_registers(stop, peripheral, values);
                }
            }
            DebugEvent::FaultInspected { stop, result } => {
                panel.apply_fault_inspected(stop, result);
            }
            DebugEvent::LiveWatchSampled {
                timestamp_ms,
                target_running,
                samples,
            } => {
                panel.apply_live_watch_samples(timestamp_ms, target_running, samples);
            }
            DebugEvent::RttState(status) => {
                panel.inspection.rtt.status = status;
            }
            DebugEvent::RttDownlinkOutcome(result) => {
                if let Err(err) = result {
                    self.notices.error(err.clone());
                    panel.error = err;
                }
            }
            DebugEvent::RttData(bytes) => {
                panel.apply_rtt_data(&bytes);
            }
            DebugEvent::RunResult(result) => {
                panel.pending = false;
                panel.error = result.err().unwrap_or_default();
                if !panel.error.is_empty() {
                    self.notices.error(panel.error.clone());
                }
            }
            DebugEvent::Breakpoint(cmd, result) => {
                panel.pending = false;
                if let Some(ix) = panel
                    .breakpoints
                    .iter()
                    .position(|b| b.requested == cmd.requested)
                {
                    let bp = &mut panel.breakpoints[ix];
                    match result {
                        Ok(_) if cmd.edit == BreakpointEdit::Remove => {
                            panel.breakpoints.remove(ix);
                        }
                        Ok(bound) => {
                            bp.bound = bound;
                            bp.enabled = cmd.edit == BreakpointEdit::Bind;
                            bp.error = None;
                        }
                        Err(e) => {
                            self.notices.error(e.clone());
                            bp.error = Some(e);
                        }
                    }
                }
            }
        }
        self.refresh_debug_rows(cx);
        if graph_changed {
            self.sync_graph_debug(cx);
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(super) fn attach_debug_mi_observer(&mut self) -> mpsc::UnboundedReceiver<String> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.debug_panel.mi_observer = Some(tx);
        rx
    }

    pub(super) fn debug_preflight_for_mode(
        &self,
        mode: &DebugMode,
    ) -> Result<
        (
            BuildArtifact,
            pinara_core::TargetChipSpec,
            pinara_core::DeviceBackendPreference,
            PathBuf,
        ),
        &'static str,
    > {
        let (artifact, _, _) = self.admitted_device_artifact()?;
        self.debug_preflight_for_artifact(artifact, mode)
    }

    fn debug_preflight_for_artifact(
        &self,
        artifact: &BuildArtifact,
        mode: &DebugMode,
    ) -> Result<
        (
            BuildArtifact,
            pinara_core::TargetChipSpec,
            pinara_core::DeviceBackendPreference,
            PathBuf,
        ),
        &'static str,
    > {
        let (chip, backend_pref) = self.flash_device_preflight()?;
        if artifact.source_state.modified_during_build {
            return Err(tr!("devices.flash.err_source_modified_during_build"));
        }
        if let Some(reason) = artifact.debug_unavailable_reason() {
            return Err(match reason {
                DebugUnavailableReason::MissingDebugLine => {
                    tr!("devices.debug.err_missing_debug_line")
                }
                DebugUnavailableReason::SplitDebugReference => tr!("devices.debug.err_split_dwarf"),
                DebugUnavailableReason::UnsupportedCompressedDebug => {
                    tr!("devices.debug.err_unsupported_compressed_dwarf")
                }
                DebugUnavailableReason::ModifiedDuringBuild => {
                    tr!("devices.flash.err_source_modified_during_build")
                }
                DebugUnavailableReason::SectionsUnparsed
                | DebugUnavailableReason::MissingDebugInfo => {
                    tr!("devices.debug.err_rebuild_with_dwarf")
                }
            });
        }
        if self
            .cmake_project
            .project_config
            .debug
            .as_ref()
            .is_some_and(|config| config.backend != "gdb-mi")
        {
            return Err(tr!("devices.debug.err_select_gdb_mi"));
        }
        if backend_pref == pinara_core::DeviceBackendPreference::OpenOcd
            && chip.target_script.is_empty()
        {
            return Err(tr!("devices.flash.err_target_script"));
        }
        let probe_for_route = self.probe_hint_for_routing(backend_pref);
        let route = DeviceBackendRouter::route(
            &chip,
            &probe_for_route,
            DeviceOperationKind::Debug,
            backend_pref,
        )
        .map_err(|_| tr!("core.flash.err_cube_no_gdb_server"))?;
        match route.backend {
            DeviceBackendKind::OpenOcd => self.validate_openocd_target(&chip)?,
            DeviceBackendKind::PyOcdPack => {
                if self.ready_pyocd_path().is_none() {
                    return Err(tr!("devices.flash.err_detect_pyocd"));
                }
            }
            DeviceBackendKind::CubeProgrammerCli => {
                return Err(tr!("core.flash.err_cube_no_gdb_server"));
            }
        }
        let gdb = self
            .ready_tool_path(ToolKind::ArmGdb)
            .ok_or(tr!("devices.debug.err_detect_arm_gdb"))?;

        // Launch writes the firmware image before debugging, so validate Flash capacity and external
        // segment loader support up front; Attach performs zero Flash writes and never depends on loaders.
        if matches!(mode, DebugMode::Launch { .. }) {
            Self::validate_write_image_preflight(&chip, route.backend, artifact)?;
            if let (Ok(active_sel), Some(inv)) = (
                self.active_probe_selector(),
                self.flash_panel.probes.inventory.as_ref(),
            ) {
                inv.validate_unique_addressing(&active_sel, route.backend, false)?;
            }
        }

        Ok((artifact.clone(), chip, backend_pref, gdb))
    }

    pub(in crate::app) fn debug_request(
        &self,
        mode: DebugMode,
    ) -> Result<RoutedDebugRequest, &'static str> {
        let (artifact, _, _) = self.admitted_device_artifact()?;
        self.debug_request_for_artifact(artifact, mode)
    }

    fn debug_request_for_artifact(
        &self,
        artifact: &BuildArtifact,
        mode: DebugMode,
    ) -> Result<RoutedDebugRequest, &'static str> {
        let (artifact, chip, backend_preference, gdb) =
            self.debug_preflight_for_artifact(artifact, &mode)?;
        let probe_selector = self.active_probe_selector()?;
        let route = DeviceBackendRouter::route(
            &chip,
            &probe_selector,
            DeviceOperationKind::Debug,
            backend_preference,
        )
        .map_err(|_| tr!("core.flash.err_cube_no_gdb_server"))?;
        if matches!(mode, DebugMode::Launch { .. })
            && let Some(inv) = self.flash_panel.probes.inventory.as_ref()
        {
            inv.validate_unique_addressing(&probe_selector, route.backend, false)?;
        }
        let openocd = self.ready_openocd_installation();
        Ok(RoutedDebugRequest {
            task_id: TaskId(self.next_task_id),
            workspace_id: self
                .workspace
                .as_ref()
                .expect("validated workspace")
                .workspace_id,
            chip,
            probe_selector,
            backend_preference,
            artifact,
            openocd: openocd.as_ref().map(|o| o.executable.clone()),
            openocd_scripts_dir: openocd.and_then(|o| o.scripts_dir),
            pyocd: self.ready_pyocd_path(),
            gdb,
            mode,
        })
    }

    pub(in crate::app) fn start_debug(
        &mut self,
        mode: DebugMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.debug_panel.task.is_some() || self.is_workflow_running() {
            return;
        }
        let Ok((artifact, _, _)) = self.admitted_device_artifact() else {
            return;
        };
        let artifact = artifact.clone();
        if self
            .ensure_probe_or_prompt(PendingProbeAction::Debug(mode.clone()), cx)
            .is_none()
        {
            return;
        }
        if let Err(err) =
            self.start_debug_with_verified_artifact(artifact, mode, None, None, None, window, cx)
        {
            self.notices.error(err.clone());
            self.debug_panel.error = err;
            cx.notify();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::app) fn start_debug_with_verified_artifact(
        &mut self,
        artifact: BuildArtifact,
        mode: DebugMode,
        workflow_run_id: Option<WorkflowRunId>,
        expected_input_version: Option<u64>,
        workflow_cancel: Option<CancelToken>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<DebugStopHandle, String> {
        if self.debug_panel.task.is_some() {
            return Err(tr!("workbench.workflow.status_workflow_debug_already_active").to_string());
        }
        let request = self
            .debug_request_for_artifact(&artifact, mode)
            .map_err(str::to_string)?;
        let task_id = request.task_id;
        self.next_task_id += 1;
        let epoch = self.workspace_epoch;
        let requested_entry_stop = match &request.mode {
            DebugMode::Launch { stop_at } => stop_at
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            DebugMode::AttachAndHalt => None,
        };
        let serial_wait = if matches!(request.mode, DebugMode::Launch { .. }) {
            let single_probe = self.is_single_probe_of_kind(request.probe_selector.probe_kind);
            let conflict_target = SerialDeviceConflictTarget::CompositeProbe {
                probe: request.probe_selector.clone(),
                single_probe_of_kind: single_probe,
            };
            match self.suspend_serial_if_conflicting(&conflict_target, task_id, cx) {
                Some((lease, waiting)) => {
                    self.debug_panel.suspended_serial = Some(lease);
                    waiting
                }
                None => Vec::new(),
            }
        } else {
            Vec::new()
        };
        self.debug_panel.requested_entry_stop = requested_entry_stop;
        self.debug_panel.workflow_launch =
            workflow_run_id.map(|id| (id, request.artifact.artifact_id.clone()));
        self.debug_panel.snapshot = Some(Box::new(request.artifact.clone()));
        self.debug_panel.verification = if matches!(request.mode, DebugMode::AttachAndHalt) {
            Verification::Unknown
        } else {
            Verification::Unverified
        };
        let launch_cancel = workflow_cancel.unwrap_or_default();
        let (stop_tx, control) = oneshot::channel();
        let stop_handle = DebugStopHandle::new(launch_cancel.clone(), stop_tx);
        let (events, mut rx) = mpsc::unbounded_channel();
        let (tx, commands) = mpsc::unbounded_channel();
        let initial = self
            .debug_panel
            .breakpoints
            .iter()
            .filter(|b| b.enabled)
            .map(|b| b.requested.clone())
            .collect();
        let controls = DebugControls {
            initial,
            commands,
            events,
        };
        self.debug_panel.commands = Some(tx);
        self.debug_panel.inspection.svd.bind_target(
            request.chip.chip_name.clone(),
            request.chip.svd_source.clone(),
        );
        self.prepare_inspection(window, cx);
        self.probe_elf_rtt_symbol_async(
            request.artifact.symbol_elf_path().to_path_buf(),
            window,
            cx,
        );
        self.debug_panel.sync_live_watch_to_session();
        self.debug_panel.error.clear();
        self.debug_panel.state = Some(DebugState::Preparing);
        let locks = self.runtime.device_locks();
        let store = self.artifact_store.clone();
        let mi_observer = self.debug_panel.mi_observer.clone();
        let serial_release_timeout = self.serial_release_timeout;
        let input_version_counter = self.workspace_input_version.clone();
        let job = self.runtime.handle().spawn(async move {
            if !serial_wait.is_empty() {
                match await_serial_release(serial_wait, &launch_cancel, serial_release_timeout)
                    .await
                {
                    Ok(()) => {}
                    Err(SerialReleaseError::Cancelled) => {
                        return Err(
                            pinara_core::tr!("engine.debug.cancelled_before_connect").into()
                        );
                    }
                    Err(SerialReleaseError::TimedOut) => {
                        return Err(
                            tr!("workbench.workflow.err_serial_release_timeout").to_string()
                        );
                    }
                }
            }
            if launch_cancel.is_cancelled() {
                return Err(pinara_core::tr!("engine.debug.cancelled_before_connect").into());
            }
            if let Some(expected_ver) = expected_input_version
                && input_version_counter.load(Ordering::SeqCst) != expected_ver
            {
                return Err(tr!("core.workflow.abort_source_modified_during_build").to_string());
            }
            run_routed_interactive_debug_session_with_mi_observer(
                request,
                &locks,
                &store,
                control,
                controls,
                mi_observer,
            )
            .await
        });
        self.debug_panel.stop = Some(stop_handle.clone());
        self.debug_panel.status = DebugState::Preparing.label().into();
        self.debug_panel.task = Some(cx.spawn_in(window, async move |this, window| {
            while let Some(event) = rx.recv().await {
                if this
                    .update_in(window, |wb, window, cx| {
                        if wb.workspace_epoch == epoch {
                            wb.apply_debug_event(event, window, cx);
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
            let outcome = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            let _ = this.update_in(window, |wb, window, cx| {
                if wb.workspace_epoch == epoch {
                    // Also discard stop data if the backend task ended without its final events.
                    if !matches!(
                        wb.debug_panel.state,
                        Some(DebugState::Idle | DebugState::Disconnected)
                    ) {
                        wb.apply_debug_event(DebugEvent::State(DebugState::Idle), window, cx);
                    }
                    let pending_lease = wb.debug_panel.suspended_serial.take();
                    let pending_wf = wb.debug_panel.workflow_launch.take();
                    let panel = &mut wb.debug_panel;
                    let failed = outcome.is_err();
                    let err_for_wf = outcome.as_ref().err().cloned();
                    panel.status = match outcome {
                        Ok(StopPolicy::Resume) => {
                            tr!("devices.debug.status_resumed_disconnected").into()
                        }
                        Ok(StopPolicy::KeepHalted) => {
                            tr!("devices.debug.status_halted_disconnected").into()
                        }
                        Err(e) if panel.state == Some(DebugState::Disconnected) => {
                            tr!("devices.debug.status_lost_connection", error = e)
                        }
                        Err(e) => tr!("devices.debug.status_ended_unknown", error = e),
                    };
                    panel.stop = None;
                    panel.commands = None;
                    panel.pending = false;
                    panel.requested_entry_stop = None;
                    panel.task = None;
                    if failed {
                        wb.status_notice = panel.status.clone();
                        if pending_wf.is_none() {
                            wb.notices.error(panel.status.clone());
                        }
                    } else {
                        wb.notices.success(panel.status.clone());
                    }
                    if let Some(lease) = pending_lease {
                        wb.resume_suspended_serial(&lease, cx);
                    }
                    if let Some((run_id, art_id)) = pending_wf {
                        let wf_res = match err_for_wf {
                            Some(e) => Err(e),
                            None => Err(wb.debug_panel.status.clone()),
                        };
                        wb.on_workflow_debug_launch_settled(run_id, art_id, wf_res, cx);
                    }
                    wb.drain_deferred_cubemx_regeneration_headless(cx);
                    if wb.debug_panel.closing {
                        wb.debug_panel.closing = false;
                        if wb.handle_window_should_close(window, cx) {
                            window.remove_window();
                        }
                    }
                    cx.notify();
                }
            });
        }));
        cx.notify();
        Ok(stop_handle)
    }

    pub(in crate::app) fn stop_esp_workflow_debug_launch(&mut self, run_id: WorkflowRunId) {
        if self
            .debug_panel
            .esp_workflow_launch
            .as_ref()
            .is_some_and(|l| l.run_id == run_id)
            && let Some(launch) = self.debug_panel.esp_workflow_launch.take()
            && let Some(tab) = self.terminal_panel.tab_mut(launch.tab_id)
        {
            tab.terminate();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::app) fn start_esp_gdb_for_workflow(
        &mut self,
        run_id: WorkflowRunId,
        bound_sdk: EspIdf,
        bound_build_dir: PathBuf,
        artifact_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if !self.cmake_project.trust_state.is_trusted() {
            return Err(tr!("devices.flash.err_trust_workspace").to_string());
        }
        if !self.settings_ui.config.terminal_enabled {
            return Err(tr!("panels.terminal.module_disabled_notice").to_string());
        }
        let live_sdk = self.selected_esp_sdk().map_err(str::to_string)?;
        if live_sdk != bound_sdk {
            return Err(tr!("core.workflow.abort_target_changed").to_string());
        }
        if self.is_building() || self.cmake_project.configuring || self.esp_flash_running() {
            return Err(tr!("devices.flash.err_wait_configure_or_build").to_string());
        }
        let root = self
            .workspace_root_path()
            .ok_or_else(|| tr!("devices.flash.err_open_cmake_project").to_string())?;
        let root = pinara_core::strip_windows_verbatim_prefix(root);
        let args = bound_sdk.args(
            &bound_build_dir,
            &["-C", &root.to_string_lossy(), "openocd", "gdb"],
        );
        let command = std::iter::once(bound_sdk.python().as_os_str())
            .chain(args.iter().map(|arg| arg.as_os_str()))
            .map(|word| pinara_core::quote_shell_word(&word.to_string_lossy()))
            .collect::<Vec<_>>()
            .join(" ");
        let shell = pinara_core::ShellChoice::new("ESP-IDF GDB", command);

        // Terminate any prior unfinished ESP workflow debug launch before spawning a fresh session.
        if let Some(prev) = self.debug_panel.esp_workflow_launch.take()
            && let Some(tab) = self.terminal_panel.tab_mut(prev.tab_id)
        {
            tab.terminate();
        }

        let Some(tab_id) = self.spawn_terminal_tab_with_environment(
            shell,
            bound_sdk.environment,
            true,
            window,
            cx,
        ) else {
            return Err(tr!("panels.terminal.module_disabled_notice").to_string());
        };

        let timeout_dur = self.workflow_esp_debug_timeout;
        let epoch = self.workspace_epoch;
        let timeout_task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(timeout_dur).await;
            let _ = this.update(cx, |wb, cx| {
                if wb.workspace_epoch != epoch {
                    return;
                }
                if wb
                    .debug_panel
                    .esp_workflow_launch
                    .as_ref()
                    .is_some_and(|l| l.run_id == run_id && l.tab_id == tab_id)
                    && let Some(launch) = wb.debug_panel.esp_workflow_launch.take()
                {
                    if let Some(tab) = wb.terminal_panel.tab_mut(launch.tab_id) {
                        tab.terminate();
                    }
                    let msg = tr!("devices.flash.status_timed_out").to_string();
                    wb.on_workflow_debug_launch_settled(
                        launch.run_id,
                        launch.artifact_id,
                        Err(msg),
                        cx,
                    );
                }
            });
        });

        self.debug_panel.esp_workflow_launch = Some(EspWorkflowDebugLaunch {
            run_id,
            artifact_id,
            tab_id,
            _timeout_task: timeout_task,
        });
        Ok(())
    }

    pub(crate) fn on_terminal_tab_launch_failed(
        &mut self,
        tab_id: u64,
        err_msg: &str,
        cx: &mut Context<Self>,
    ) {
        if self
            .debug_panel
            .esp_workflow_launch
            .as_ref()
            .is_some_and(|l| l.tab_id == tab_id)
            && let Some(launch) = self.debug_panel.esp_workflow_launch.take()
        {
            self.on_workflow_debug_launch_settled(
                launch.run_id,
                launch.artifact_id,
                Err(err_msg.to_string()),
                cx,
            );
        }
    }

    pub(crate) fn on_terminal_tab_output(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        if !self
            .debug_panel
            .esp_workflow_launch
            .as_ref()
            .is_some_and(|l| l.tab_id == tab_id)
        {
            return;
        }
        let Some(text) = self
            .terminal_panel
            .tab(tab_id)
            .map(|t| t.screen.dump_plain_text())
        else {
            return;
        };

        let mut observed_outcome: Option<Result<(), String>> = None;
        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }
            let lower = line.to_ascii_lowercase();
            if lower.contains("failed due to errors in openocd")
                || lower.contains("error starting openocd")
                || lower.contains("openocd_scripts not found")
                || lower.contains("elf file not found")
                || lower.contains("remote communication error")
                || lower.contains("connection timed out")
            {
                observed_outcome = Some(Err(line.to_string()));
                break;
            }
            let hits_entry_bp = (lower.contains("temporary breakpoint")
                || lower.contains("hardware assisted breakpoint")
                || lower.contains("hit breakpoint")
                || lower.starts_with("breakpoint "))
                && lower.contains("app_main");
            if hits_entry_bp {
                observed_outcome = Some(Ok(()));
                break;
            }
        }

        if let Some(outcome) = observed_outcome
            && let Some(launch) = self.debug_panel.esp_workflow_launch.take()
        {
            self.on_workflow_debug_launch_settled(launch.run_id, launch.artifact_id, outcome, cx);
        }
    }

    pub(crate) fn on_terminal_tab_exited(
        &mut self,
        tab_id: u64,
        exit_code: i32,
        cx: &mut Context<Self>,
    ) {
        if !self
            .debug_panel
            .esp_workflow_launch
            .as_ref()
            .is_some_and(|l| l.tab_id == tab_id)
        {
            return;
        }
        let last_line = self
            .terminal_panel
            .tab(tab_id)
            .map(|t| t.screen.dump_plain_text())
            .and_then(|txt| {
                txt.lines()
                    .rev()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .map(str::to_string)
            });
        if let Some(launch) = self.debug_panel.esp_workflow_launch.take() {
            let detail = match last_line {
                Some(line) => format!("exit {exit_code}: {line}"),
                None => format!("exit {exit_code}"),
            };
            let err = tr!(
                "workbench.workflow.err_esp_debug_command_failed",
                detail = detail
            );
            self.on_workflow_debug_launch_settled(launch.run_id, launch.artifact_id, Err(err), cx);
        }
    }

    fn esp_gdb_terminal(
        &self,
    ) -> Result<
        (
            pinara_core::ShellChoice,
            pinara_engine::cmake::esp_idf::EspIdf,
        ),
        &'static str,
    > {
        if !self.cmake_project.trust_state.is_trusted() {
            return Err(tr!("devices.flash.err_trust_workspace"));
        }
        if !self.settings_ui.config.terminal_enabled {
            return Err(tr!("panels.terminal.module_disabled_notice"));
        }
        let sdk = self.selected_esp_sdk()?;
        let root = self
            .workspace_root_path()
            .ok_or(tr!("devices.flash.err_open_cmake_project"))?;
        if self.is_building() || self.cmake_project.configuring || self.esp_flash_running() {
            return Err(tr!("devices.flash.err_wait_configure_or_build"));
        }
        let root = pinara_core::strip_windows_verbatim_prefix(root);
        let args = sdk.args(
            &sdk.build_dir(&root),
            &["-C", &root.to_string_lossy(), "openocd", "gdb"],
        );
        let command = std::iter::once(sdk.python().as_os_str())
            .chain(args.iter().map(|arg| arg.as_os_str()))
            .map(|word| pinara_core::quote_shell_word(&word.to_string_lossy()))
            .collect::<Vec<_>>()
            .join(" ");
        Ok((pinara_core::ShellChoice::new("ESP-IDF GDB", command), sdk))
    }

    #[inline(never)]
    fn render_esp_debug_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let launch = self.esp_gdb_terminal();
        let detail = launch
            .as_ref()
            .err()
            .copied()
            .unwrap_or(tr!("devices.debug.esp_terminal_hint"));
        v_flex()
            .p_2()
            .gap_2()
            .text_sm()
            .child(
                h_flex().child(
                    Button::new("esp-gdb")
                        .primary()
                        .small()
                        .label(tr!("devices.debug.esp_terminal_action"))
                        .disabled(launch.is_err())
                        .on_click(cx.listener(|wb, _, window, cx| {
                            if let Ok((shell, sdk)) = wb.esp_gdb_terminal() {
                                if let Some(tab) = wb
                                    .terminal_panel
                                    .tabs
                                    .iter()
                                    .find(|t| t.shell == shell && t.is_running())
                                {
                                    let id = tab.id;
                                    wb.terminal_panel_visible = true;
                                    wb.select_terminal_tab(id, window, cx);
                                } else {
                                    wb.spawn_terminal_tab_with_environment(
                                        shell,
                                        sdk.environment,
                                        true,
                                        window,
                                        cx,
                                    );
                                }
                            }
                        })),
                ),
            )
            .child(detail)
            .into_any_element()
    }

    #[inline(never)]
    pub(crate) fn render_debug_panel(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        if self.cmake_project.project_config.build.is_esp_idf() {
            return self.render_esp_debug_panel(cx);
        }
        let panel = &self.debug_panel;
        let active = panel.task.is_some();
        let muted = cx.theme().muted_foreground;
        let wide = window.viewport_size().width >= window.rem_size() * 50.;
        let mut row = h_flex().flex_shrink_0().flex_wrap().gap_1();
        let mut disconnect = h_flex().flex_shrink_0().flex_wrap().gap_2();
        let mut context = h_flex().flex_shrink_0().flex_wrap().gap_2().text_xs();
        let mut details = v_flex().flex_shrink_0().gap_1().text_xs().text_color(muted);
        let mut has_details = panel.snapshot.is_some();
        let mut notices = Vec::new();
        let source_notice;
        if active {
            source_notice = panel
                .snapshot
                .as_deref()
                .and_then(|artifact| self.debug_source_notice(artifact));
            for (id, label, icon, action) in [
                (
                    "debug-continue",
                    tr!("devices.debug.action_continue"),
                    PinaraIcon::Play,
                    RunAction::Continue,
                ),
                (
                    "debug-interrupt",
                    tr!("devices.debug.action_interrupt"),
                    PinaraIcon::Pause,
                    RunAction::Interrupt,
                ),
                (
                    "debug-next",
                    tr!("devices.debug.action_next"),
                    PinaraIcon::StepOver,
                    RunAction::Next,
                ),
                (
                    "debug-step",
                    tr!("devices.debug.action_step"),
                    PinaraIcon::StepInto,
                    RunAction::Step,
                ),
                (
                    "debug-finish",
                    tr!("devices.debug.action_finish"),
                    PinaraIcon::StepOut,
                    RunAction::Finish,
                ),
            ] {
                let available = if action == RunAction::Interrupt {
                    panel.state == Some(DebugState::Running)
                } else {
                    panel.halted()
                };
                if action == RunAction::Next {
                    row = row.child(ui::vdivider(cx));
                }
                let button = Button::new(id).small().icon(icon.sized(15.));
                let button = match action {
                    RunAction::Continue | RunAction::Interrupt if available => button.primary(),
                    RunAction::Continue | RunAction::Interrupt => button,
                    _ => button.ghost(),
                };
                row = row.child(
                    button
                        .label(label)
                        .disabled(!available || panel.pending || panel.stop.is_none())
                        .on_click(cx.listener(move |wb, _, _, cx| {
                            wb.debug_panel.send(DebugCommand::Run(action));
                            cx.notify();
                        })),
                );
            }
            for (id, label, policy) in [
                (
                    "debug-stop-resume",
                    tr!("devices.debug.action_stop_resume"),
                    StopPolicy::Resume,
                ),
                (
                    "debug-stop-halt",
                    tr!("devices.debug.action_stop_halt"),
                    StopPolicy::KeepHalted,
                ),
            ] {
                disconnect = disconnect.child(
                    Button::new(id)
                        .small()
                        .icon(PinaraIcon::Stop.sized(13.))
                        .label(label)
                        .disabled(
                            panel.stop.is_none() || panel.state == Some(DebugState::Disconnected),
                        )
                        .on_click(cx.listener(move |wb, _, _, cx| {
                            wb.debug_panel.stop(policy);
                            wb.sync_graph_debug(cx);
                            cx.notify();
                        })),
                );
            }
        } else {
            let launch_cfg = self
                .cmake_project
                .project_config
                .debug
                .clone()
                .unwrap_or_default();
            let launch_mode = DebugMode::Launch {
                stop_at: launch_cfg.stop_at,
            };
            let attach_mode = DebugMode::AttachAndHalt;
            let launch_preflight = self.debug_preflight_for_mode(&launch_mode);
            let attach_preflight = self.debug_preflight_for_mode(&attach_mode);
            let probe_res = self.workspace_probe_resolution();
            let can_prompt_multi = matches!(probe_res, Ok(ProbeResolution::NeedsUserChoice(_)));
            let launch_request = self.debug_request(launch_mode);
            let attach_request = self.debug_request(attach_mode);
            let can_launch =
                launch_request.is_ok() || (launch_preflight.is_ok() && can_prompt_multi);
            let can_attach =
                attach_request.is_ok() || (attach_preflight.is_ok() && can_prompt_multi);
            let display_preflight = launch_preflight.as_ref().or(attach_preflight.as_ref());

            source_notice = display_preflight
                .ok()
                .and_then(|(art, _, _, _)| self.debug_source_notice(art));

            if let Ok((art, chip, backend_pref, _)) = display_preflight {
                let probe_sel = self.probe_hint_for_routing(*backend_pref);
                if let Ok(route) = DeviceBackendRouter::route(
                    chip,
                    &probe_sel,
                    DeviceOperationKind::Debug,
                    *backend_pref,
                ) {
                    if route.support_tier == SupportTier::Experimental {
                        notices.push(tr!(
                            "devices.debug.experimental_tier_notice",
                            chip = chip.display_name.as_str(),
                            probe = probe_sel.probe_kind.label(),
                            backend = route.backend.label()
                        ));
                    }
                    has_details = true;
                    if panel.details_expanded {
                        let mut badges = h_flex()
                            .flex_wrap()
                            .gap_1p5()
                            .items_center()
                            .child(if route.support_tier == SupportTier::Verified {
                                Tag::success().xsmall().child(route.support_tier.label())
                            } else {
                                Tag::warning().xsmall().child(route.support_tier.label())
                            })
                            .child(Tag::info().xsmall().child(route.backend.label()));
                        if !art.debug_info.dwarf_versions.is_empty()
                            || art.debug_info.has_compressed_debug
                        {
                            let versions = if art.debug_info.dwarf_versions.is_empty() {
                                "?".to_owned()
                            } else {
                                art.debug_info
                                    .dwarf_versions
                                    .iter()
                                    .map(u8::to_string)
                                    .collect::<Vec<_>>()
                                    .join("/")
                            };
                            let compressed = if art.debug_info.has_compressed_debug {
                                tr!("devices.debug.dwarf_compressed_suffix")
                            } else {
                                ""
                            };
                            badges = badges.child(Tag::info().xsmall().child(tr!(
                                "devices.debug.dwarf_summary_badge",
                                versions = versions,
                                compressed = compressed
                            )));
                        }
                        details = details.child(badges);
                    }
                }
            }

            let primary_req = launch_request.as_ref().or(attach_request.as_ref());
            let target = match (primary_req, display_preflight, can_prompt_multi) {
                (Ok(req), _, _) => {
                    let probe = &req.probe_selector;
                    let label = if self.is_single_probe_of_kind(probe.probe_kind) {
                        probe.probe_kind.label().to_owned()
                    } else {
                        probe.display_label()
                    };
                    Some((&req.artifact, &req.chip, label))
                }
                (Err(_), Ok((art, chip, _, _)), true) => {
                    Some((art, chip, tr!("devices.flash.choose_probe").to_owned()))
                }
                (Err(reason), _, _) => {
                    context = context.child(div().text_color(cx.theme().warning).child(*reason));
                    None
                }
            };
            if let Some((art, chip, probe)) = target {
                let bound_note = art
                    .program_image
                    .as_ref()
                    .map(|img| {
                        tr!(
                            "devices.debug.bound_image_suffix",
                            format = img.format.short_label(),
                            size = format_memory_bytes(img.image_byte_len)
                        )
                    })
                    .unwrap_or_default();
                context = context.child(div().text_color(muted).child(format!(
                    "{} · {probe} · {}{bound_note}",
                    chip.display_name,
                    art.target_name.as_deref().unwrap_or("ELF")
                )));
                has_details = true;
                if panel.details_expanded {
                    let full_probe = primary_req
                        .map(|req| req.probe_selector.display_label())
                        .unwrap_or(probe);
                    details = details.child(format!("{full_probe} · {}", art.artifact_id));
                }
            }
            row = row.child(
                Button::new("debug-launch")
                    .primary()
                    .small()
                    .icon(PinaraIcon::Play.sized(14.))
                    .label(tr!("devices.debug.action_launch_debug"))
                    .disabled(!can_launch)
                    .on_click(cx.listener(|wb, _, window, cx| {
                        let config = wb
                            .cmake_project
                            .project_config
                            .debug
                            .clone()
                            .unwrap_or_default();
                        wb.start_debug(
                            DebugMode::Launch {
                                stop_at: config.stop_at,
                            },
                            window,
                            cx,
                        );
                    })),
            );
            row = row.child(
                Button::new("debug-attach")
                    .small()
                    .icon(PinaraIcon::Chip.sized(14.))
                    .label(tr!("devices.debug.action_attach_halt"))
                    .disabled(!can_attach)
                    .on_click(cx.listener(|wb, _, window, cx| {
                        wb.start_debug(DebugMode::AttachAndHalt, window, cx)
                    })),
            );
            row = row.child(
                Button::new("debug-profile")
                    .ghost()
                    .small()
                    .icon(PinaraIcon::Settings.sized(14.))
                    .label(tr!("devices.debug.action_board_profile"))
                    .on_click(
                        cx.listener(|wb, _, _, cx| wb.open_results_tab(ResultsTab::Flash, cx)),
                    ),
            );
        }
        let mut header = Self::debug_pane_header(cx)
            .child(PinaraIcon::Terminal.sized(15.))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(tr!("devices.debug.session")),
            );
        if let Some(state) = panel.state.filter(|_| active) {
            let color = match state {
                DebugState::Running | DebugState::Verified => cx.theme().success,
                DebugState::Halted | DebugState::EntryUnavailable => cx.theme().warning,
                DebugState::Failed | DebugState::Disconnected => cx.theme().danger,
                _ => cx.theme().primary,
            };
            header = header.child(ui::status_pill(state.label(), color, cx.theme()));
        }
        if let Some(notice) = source_notice {
            notices.push(notice);
        }
        if active && let Some(built) = self.rebuilt_debug_artifact() {
            notices.push(tr!(
                "devices.debug.rebuilt_artifact_notice",
                artifact_id = built.artifact_id.as_str()
            ));
        }
        if let Some(loc) = &panel.stopped {
            let reason = match panel.reason.as_str() {
                "breakpoint-hit" => tr!("devices.debug.stop_breakpoint"),
                "function-finished" => tr!("devices.debug.stop_return"),
                "end-stepping-range" => tr!("devices.debug.stop_step"),
                other => other,
            };
            context = context
                .child(PinaraIcon::Locate.sized(15.))
                .child(self.debug_source_link("debug-stopped", loc, cx))
                .child(
                    div()
                        .id("debug-stop-reason")
                        .text_color(muted)
                        .tooltip({
                            let raw = panel.reason.clone();
                            move |window, cx| Tooltip::new(raw.clone()).build(window, cx)
                        })
                        .child(reason.to_owned()),
                );
        } else if panel.halted() {
            context = context.child(tr!(
                "devices.debug.stop_no_source_location",
                reason = panel.reason.as_str()
            ));
        }
        if has_details {
            header = header.child(div().flex_1()).child(
                Button::new("debug-details")
                    .ghost()
                    .xsmall()
                    .compact()
                    .icon(if panel.details_expanded {
                        PinaraIcon::ChevronDown
                    } else {
                        PinaraIcon::ChevronRight
                    })
                    .label(tr!("devices.debug.details"))
                    .on_click(cx.listener(|wb, _, _, cx| {
                        wb.debug_panel.details_expanded = !wb.debug_panel.details_expanded;
                        cx.notify();
                    })),
            );
        }
        let mut body = v_flex()
            .flex_shrink_0()
            .min_w_0()
            .px_3()
            .py_2()
            .gap_2()
            .text_sm()
            .child(row)
            .child(context);
        if active && let Some(snapshot) = &panel.snapshot {
            body = body.child(
                h_flex()
                    .gap_2()
                    .text_xs()
                    .text_color(muted)
                    .child(PinaraIcon::Chip.sized(14.))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(snapshot.target_name.clone().unwrap_or_else(|| "ELF".into())),
                    )
                    .child(ui::vdivider(cx))
                    .child(panel.verification.label()),
            );
        }
        for notice in notices {
            body = body.child(div().text_color(cx.theme().warning).child(notice));
        }
        if has_details && panel.details_expanded {
            if let Some(snapshot) = &panel.snapshot {
                let label = if active {
                    tr!("devices.debug.snapshot_current")
                } else {
                    tr!("devices.debug.snapshot_previous")
                };
                let identity =
                    format!("{label} {} · {}", snapshot.artifact_id, snapshot.elf_sha256);
                details = details.child(
                    div()
                        .id("debug-snapshot")
                        .truncate()
                        .child(identity.clone())
                        .tooltip(move |window, cx| {
                            Tooltip::new(identity.clone()).build(window, cx)
                        }),
                );
                if !active {
                    details = details.child(panel.verification.label());
                }
            }
            body = body.child(details);
        }
        if active {
            body = body.child(
                disconnect
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .pt_2(),
            );
        }
        let session = v_flex()
            .min_w_0()
            .bg(cx.theme().muted.opacity(0.28))
            .child(header)
            .child(body);
        let breakpoints = self.render_debug_breakpoints(wide, cx);
        if wide {
            h_flex()
                .size_full()
                .child(
                    session
                        .id("debug-scroll")
                        .w(relative(0.4))
                        .min_w(rems(25.))
                        .h_full()
                        .border_r_1()
                        .border_color(cx.theme().border)
                        .overflow_y_scrollbar(),
                )
                .child(breakpoints)
                .into_any_element()
        } else {
            v_flex()
                .id("debug-scroll")
                .size_full()
                .overflow_y_scrollbar()
                .child(session.flex_shrink_0())
                .child(breakpoints)
                .into_any_element()
        }
    }

    fn debug_pane_header(cx: &Context<Self>) -> gpui_kit::Div {
        h_flex()
            .flex_shrink_0()
            .flex_wrap()
            .gap_2()
            .px_3()
            .py_1p5()
            .min_h(rems(2.25))
            .border_b_1()
            .border_color(cx.theme().border)
    }

    fn debug_source_path<'a>(&self, path: &'a Path) -> &'a Path {
        self.workspace_root_path()
            .and_then(|root| super::tree_relative_path(path, root))
            .unwrap_or(path)
    }

    fn debug_source_link(
        &self,
        id: impl Into<gpui_kit::SharedString>,
        source: &SourceLine,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path = self.debug_source_path(&source.path);
        let name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        let tooltip = format!("{}:{}", source.path.display(), source.line);
        let mut link = h_flex()
            .id(id.into())
            .test_support()
            .min_w_0()
            .gap_2()
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .child(
                h_flex()
                    .min_w_0()
                    .font_weight(FontWeight::MEDIUM)
                    .child(div().truncate().child(name.into_owned()))
                    .child(div().flex_shrink_0().child(format!(":{}", source.line))),
            );
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            link = link.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(parent.display().to_string()),
            );
        }
        if self.can_navigate_debug_source(source) {
            let source = source.clone();
            let primary = cx.theme().primary;
            link = link
                .cursor_pointer()
                .hover(move |s| s.text_color(primary))
                .on_click(cx.listener(move |wb, _, window, cx| {
                    wb.record_navigation(cx);
                    wb.navigate_debug_source(Some(source.clone()), window, cx);
                }));
        }
        link.into_any_element()
    }

    #[inline(never)]
    fn render_debug_breakpoints(&self, wide: bool, cx: &mut Context<Self>) -> AnyElement {
        let panel = &self.debug_panel;
        let muted = cx.theme().muted_foreground;
        let header = Self::debug_pane_header(cx)
            .child(div().size(px(9.)).rounded_full().bg(cx.theme().danger))
            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).child(tr!(
                "devices.debug.breakpoints",
                count = panel.breakpoints.len()
            )))
            .child(div().flex_1())
            .child(
                Button::new("debug-toggle-breakpoint")
                    .ghost()
                    .xsmall()
                    .compact()
                    .label(tr!("devices.debug.action_toggle_breakpoint"))
                    .disabled(!panel.can_edit() || self.current_debug_line(cx).is_none())
                    .on_click(cx.listener(|wb, _, _, cx| wb.toggle_source_breakpoint(cx))),
            );
        let mut list = v_flex().min_w_0().py_1().text_sm();
        if panel.breakpoints.is_empty() {
            list = list.child(
                div()
                    .p_3()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("devices.debug.breakpoints_empty")),
            );
        }
        for (ix, bp) in panel.breakpoints.iter().enumerate() {
            let source = &bp.requested;
            let location = format!(
                "{}:{}",
                self.debug_source_path(&source.path).display(),
                source.line
            );
            let state = bp.status(self.workspace_root_path());
            let color = if bp.error.is_some() {
                cx.theme().danger
            } else if bp.bound.is_some() {
                cx.theme().success
            } else {
                muted
            };
            let (edit, action) = if bp.enabled {
                (BreakpointEdit::Disable, tr!("devices.debug.action_disable"))
            } else {
                (BreakpointEdit::Bind, tr!("devices.debug.action_enable"))
            };
            let hover = cx.theme().muted;
            let mut row = h_flex()
                .flex_shrink_0()
                .px_3()
                .py_1()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.5))
                .hover(move |s| s.bg(hover))
                .gap_2()
                .child(
                    Checkbox::new(gpui_kit::SharedString::from(format!(
                        "debug-bp-enable-{ix}"
                    )))
                    .small()
                    .checked(bp.enabled)
                    .accessibility_label(location)
                    .tooltip(action)
                    .disabled(!panel.can_edit())
                    .on_click(cx.listener(move |wb, _, _, cx| wb.edit_breakpoint(ix, edit, cx))),
                )
                .child(
                    div()
                        .w(relative(0.42))
                        .min_w_0()
                        .overflow_hidden()
                        .text_color(if bp.enabled {
                            cx.theme().foreground
                        } else {
                            muted
                        })
                        .child(self.debug_source_link(format!("debug-bp-source-{ix}"), source, cx)),
                )
                .child(
                    div()
                        .id(("debug-bp-status", ix))
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(color)
                        .truncate()
                        .child(state.clone())
                        .tooltip(move |window, cx| Tooltip::new(state.clone()).build(window, cx)),
                )
                .child(
                    Button::new(gpui_kit::SharedString::from(format!(
                        "debug-bp-remove-{ix}"
                    )))
                    .ghost()
                    .with_size(px(ui::ICON_BTN_COMPACT))
                    .icon(PinaraIcon::Close)
                    .tooltip(tr!("devices.debug.action_remove"))
                    .disabled(!panel.can_edit())
                    .on_click(cx.listener(move |wb, _, _, cx| {
                        wb.edit_breakpoint(ix, BreakpointEdit::Remove, cx)
                    })),
                );
            if let Some(bound) = &bp.bound
                && panel.stopped.as_ref() == Some(&bound.actual)
            {
                row = row.bg(cx.theme().primary.opacity(0.08));
            }
            list = list.child(row);
        }
        let pane = v_flex().min_w_0().child(header);
        if wide {
            pane.flex_1()
                .h_full()
                .child(
                    list.id("debug-breakpoints-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scrollbar(),
                )
                .into_any_element()
        } else {
            pane.flex_shrink_0()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(list)
                .into_any_element()
        }
    }
}

#[cfg(test)]
mod tests;
