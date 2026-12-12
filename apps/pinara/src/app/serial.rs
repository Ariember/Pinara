//! Serial workbench actions. A physical connection owns its write handle, capture
//! commands and bounded display queue. A reconnect creates all three again.
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::{Context, Subscription, Task, Window};
use pinara_core::serial::{SerialConfig, SerialPortInfo};
use pinara_core::serial_log::{
    SerialDirection, SerialFormat, SerialLog, SerialNewline, SerialTimestamp, encode_send,
};
use pinara_core::{
    ProjectSerialConfig, SerialDeviceConflictTarget, TaskId, WorkspaceEpoch,
    serial_port_matches_conflict_target, tr,
};
use pinara_engine::process::CancelToken;
use pinara_engine::serial::{
    SerialError, SerialErrorKind, SerialEvent, SerialSession, enumerate_serial_ports, open_serial,
};
use pinara_engine::serial_recording::{RecordingSummary, SerialRecorder, export_serial_log};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use super::PinaraWorkbench;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum SerialState {
    #[default]
    Disconnected,
    Connecting,
    Connected,
    Closing,
    Reconnecting,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::app) struct SuspendedSerialLease {
    pub(in crate::app) port: SerialPortInfo,
    pub(in crate::app) workspace_epoch: WorkspaceEpoch,
    pub(in crate::app) owner_task_id: TaskId,
}

#[cfg(test)]
type PortEnumerator = std::sync::Arc<dyn Fn() -> Result<Vec<SerialPortInfo>, String> + Send + Sync>;

#[derive(Default)]
pub(super) struct SerialPanel {
    pub(super) ports: Vec<SerialPortInfo>,
    pub(super) selected: Option<SerialPortInfo>,
    pub(super) settings: ProjectSerialConfig,
    pub(super) state: SerialState,
    pub(super) status: String,
    pub(super) log: SerialLog,
    pub(super) scanning: bool,
    pub(super) recording: bool,
    pub(super) recording_dropped: u64,
    pub(super) file_busy: bool,
    pub(super) file_status: String,
    pub(super) sending: bool,
    generation: u64,
    scan_generation: u64,
    scan_cancel: Option<CancelToken>,
    session_cancel: Option<CancelToken>,
    session: Option<SerialSession>,
    commands: Option<mpsc::Sender<SerialCommand>>,
    exporting: bool,
    capture_pending: bool,
    session_done: Option<watch::Receiver<bool>>,
    monitor: Option<Task<()>>,
    export_done: Option<watch::Receiver<bool>>,
    export_cancel: Option<CancelToken>,
    retiring: Vec<watch::Receiver<bool>>,
    quit: Option<Subscription>,
    closing_window: bool,
    settings_initialized: bool,
    pub(in crate::app) suspended_for_flash: Option<SuspendedSerialLease>,
    pending_resumed_marker_generation: Option<u64>,
    #[cfg(test)]
    pub(in crate::app) ports_enumerator_override: Option<PortEnumerator>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum SerialReleaseError {
    Cancelled,
    TimedOut,
}

enum SerialCommand {
    Write(SerialSession, Vec<u8>),
    Start(PathBuf),
    Stop,
}

enum Update {
    Written(Result<(SerialTimestamp, Vec<u8>), String>),
    Opened(SerialPortInfo, SerialSession),
    Received {
        gap: u64,
        at: SerialTimestamp,
        bytes: Vec<u8>,
        recording_dropped: Option<u64>,
    },
    Gap(u64),
    Capture {
        active: bool,
        message: Result<String, String>,
    },
}

impl SerialPanel {
    pub(super) fn settings_mut(&mut self) -> &mut ProjectSerialConfig {
        self.settings_initialized = true;
        &mut self.settings
    }

    pub(super) fn apply_project_settings(&mut self, settings: Option<&ProjectSerialConfig>) {
        if !self.settings_initialized
            && let Some(settings) = settings
        {
            self.settings_initialized = true;
            if self.state == SerialState::Disconnected {
                self.settings = settings.clone();
            }
        }
    }

    fn unfinished(&self) -> impl Iterator<Item = &watch::Receiver<bool>> {
        self.retiring
            .iter()
            .chain(&self.session_done)
            .chain(&self.export_done)
            .filter(|done| !*done.borrow() && done.has_changed().is_ok())
    }

    pub(super) fn reset_for_workspace(&mut self) {
        let retiring = self.unfinished().cloned().collect();
        let quit = self.quit.take();
        let generation = self.generation + 1;
        let scan_generation = self.scan_generation + 1;
        // Drop cancels this workspace's I/O. Its workers retain their own recorder
        // through the final flush, even after their display receiver disappears.
        *self = Self::default();
        self.generation = generation;
        self.scan_generation = scan_generation;
        self.quit = quit;
        self.retiring = retiring;
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation
    }

    fn cancel_scan(&mut self) {
        self.scan_generation += 1;
        self.scanning = false;
        if let Some(cancel) = self.scan_cancel.take() {
            cancel.cancel();
        }
    }

    pub(super) fn shutdown(&mut self) {
        self.cancel_scan();
        if let Some(cancel) = &self.session_cancel {
            self.state = SerialState::Closing;
            cancel.cancel();
        }
    }

    fn apply(&mut self, generation: u64, update: Update) -> Option<Result<String, String>> {
        if self.generation != generation {
            return None;
        }
        match update {
            Update::Written(result) => {
                self.sending = false;
                match result {
                    Ok((at, bytes)) => {
                        self.log.push(SerialDirection::Tx, at, &bytes);
                        self.status = tr!("devices.serial.status_sent_bytes", bytes = bytes.len());
                        return Some(Ok(self.status.clone()));
                    }
                    Err(error) => {
                        self.status = tr!("devices.serial.status_send_failed", error = error);
                        return Some(Err(self.status.clone()));
                    }
                }
            }
            Update::Opened(port, session) if self.state != SerialState::Closing => {
                if self.pending_resumed_marker_generation == Some(generation) {
                    self.pending_resumed_marker_generation = None;
                    self.log.push_marker(
                        SerialTimestamp::now(),
                        &tr!(
                            "workbench.workflow.serial_marker_resumed",
                            port = port.port_name.as_str()
                        ),
                    );
                }
                self.status = tr!(
                    "devices.serial.status_connected",
                    port = port.port_name.as_str()
                );
                self.selected = Some(port);
                self.session = Some(session);
                self.state = SerialState::Connected;
                return Some(Ok(self.status.clone()));
            }
            Update::Opened(..) => {}
            Update::Received {
                gap,
                at,
                bytes,
                recording_dropped,
            } => {
                if let Some(dropped) = recording_dropped {
                    self.recording_dropped = dropped;
                }
                if gap > 0 {
                    self.log.record_gap(gap);
                }
                self.log.push(SerialDirection::Rx, at, &bytes);
            }
            Update::Gap(bytes) => self.log.record_gap(bytes),
            Update::Capture { active, message } => {
                if active {
                    self.recording_dropped = 0;
                }
                self.recording = active;
                self.capture_pending = false;
                self.file_busy = self.exporting;
                self.file_status = match &message {
                    Ok(msg) | Err(msg) => msg.clone(),
                };
                return Some(message);
            }
        }
        None
    }
}

impl Drop for SerialPanel {
    fn drop(&mut self) {
        self.shutdown();
        if let Some(cancel) = &self.export_cancel {
            cancel.cancel();
        }
    }
}

// COM aliases may be reassigned. Require one present, nonempty PnP instance ID.
pub(super) fn find_device<'a>(
    ports: &'a [SerialPortInfo],
    selected: &SerialPortInfo,
) -> Result<Option<&'a SerialPortInfo>, &'static str> {
    if selected.device_id.is_empty() {
        return Err(tr!("devices.serial.err_missing_device_id"));
    }
    let mut matches = ports
        .iter()
        .filter(|p| p.device_id.eq_ignore_ascii_case(&selected.device_id));
    let found = matches.next();
    if matches.next().is_some() {
        Err(tr!("devices.serial.err_duplicate_device_id"))
    } else {
        Ok(found)
    }
}

impl PinaraWorkbench {
    pub(super) fn serial_select(&mut self, port: SerialPortInfo, cx: &mut Context<Self>) {
        let panel = &mut self.serial_panel;
        if panel.state == SerialState::Disconnected && panel.ports.contains(&port) {
            panel.suspended_for_flash = None;
            panel.pending_resumed_marker_generation = None;
            panel.selected = Some(port);
            panel.status.clear();
            cx.notify();
        }
    }

    pub(super) fn serial_refresh(&mut self, cx: &mut Context<Self>) {
        let panel = &mut self.serial_panel;
        panel.cancel_scan();
        let generation = panel.scan_generation;
        let cancel = CancelToken::new();
        panel.scan_cancel = Some(cancel.clone());
        panel.scanning = true;
        let job = self.runtime.handle().spawn(enumerate_serial_ports(cancel));
        cx.spawn(async move |this, cx| {
            let result = job
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r.map_err(|e| e.to_string()));
            let _ = this.update(cx, |this, cx| {
                let panel = &mut this.serial_panel;
                if panel.scan_generation != generation {
                    return;
                }
                panel.scan_cancel = None;
                panel.scanning = false;
                match result {
                    Ok(ports) => {
                        if panel.state == SerialState::Disconnected {
                            if let Some(updated) = panel
                                .selected
                                .as_ref()
                                .and_then(|s| find_device(&ports, s).ok().flatten())
                            {
                                panel.selected = Some(updated.clone());
                            }
                            panel.status = tr!(
                                "devices.serial.status_enumerated_ports",
                                count = ports.len()
                            );
                            this.notices.success(panel.status.clone());
                        }
                        panel.ports = ports;
                    }
                    Err(error) => {
                        panel.status = tr!("devices.serial.status_enum_failed", error = error);
                        this.notices.error(panel.status.clone());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn serial_connect(&mut self, cx: &mut Context<Self>) {
        self.serial_panel.suspended_for_flash = None;
        self.serial_panel.pending_resumed_marker_generation = None;
        self.start_serial_with_resume_marker(false, false, cx);
    }

    pub(super) fn serial_reconnect(&mut self, cx: &mut Context<Self>) {
        self.start_serial_with_resume_marker(true, false, cx);
    }

    pub(super) fn serial_close(&mut self, cx: &mut Context<Self>) {
        let panel = &mut self.serial_panel;
        panel.suspended_for_flash = None;
        panel.pending_resumed_marker_generation = None;
        panel.shutdown();
        if panel.state == SerialState::Closing {
            panel.status = tr!("devices.serial.status_closing").into();
        }
        cx.notify();
    }

    /// Used at both normal window-close sites, after resolving unsaved documents.
    /// Keep the runtime and receiver alive until the handle closes and disk work flushes.
    pub(super) fn serial_stop_before_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let panel = &mut self.serial_panel;
        panel.shutdown();
        if panel.closing_window {
            return true;
        }
        let waiting: Vec<_> = panel.unfinished().cloned().collect();
        if waiting.is_empty() {
            return false;
        }
        panel.closing_window = true;
        cx.spawn_in(window, async move |this, window| {
            for mut done in waiting {
                let _ = done.wait_for(|done| *done).await;
            }
            let _ = this.update_in(window, |this, window, cx| {
                this.serial_panel.closing_window = false;
                if this.handle_window_should_close(window, cx) {
                    window.remove_window();
                }
            });
        })
        .detach();
        true
    }

    fn install_serial_quit(&mut self, cx: &mut Context<Self>) {
        if self.serial_panel.quit.is_some() {
            return;
        }
        self.serial_panel.quit = Some(cx.on_app_quit(|this, _| {
            let panel = &mut this.serial_panel;
            panel.shutdown();
            panel.monitor.take();
            let waiting: Vec<_> = panel.unfinished().cloned().collect();
            async move {
                for mut done in waiting {
                    let _ = done.wait_for(|done| *done).await;
                }
            }
        }));
    }

    /// Suspends the active Serial Monitor session if and only if its connected port matches the
    /// physical device identity claimed by `target` (`W2-01` §5.4.2).
    ///
    /// Returns the lease plus `watch::Receiver<bool>` handles that resolve once the OS COM handle
    /// is completely closed on the worker thread.
    pub(in crate::app) fn suspend_serial_if_conflicting(
        &mut self,
        target: &SerialDeviceConflictTarget,
        owner_task_id: TaskId,
        cx: &mut Context<Self>,
    ) -> Option<(SuspendedSerialLease, Vec<watch::Receiver<bool>>)> {
        let panel = &mut self.serial_panel;
        if panel.state == SerialState::Disconnected || panel.closing_window {
            return None;
        }
        let active_port = panel.selected.clone()?;
        if !serial_port_matches_conflict_target(&active_port, target) {
            return None;
        }

        let waiting: Vec<watch::Receiver<bool>> = panel.unfinished().cloned().collect();
        panel.cancel_scan();
        panel.generation = panel.generation.saturating_add(1);
        panel.pending_resumed_marker_generation = None;
        if let Some(cancel) = panel.session_cancel.take() {
            cancel.cancel();
        }
        if let Some(done) = panel.session_done.take() {
            panel.retiring.push(done);
        }
        panel.state = SerialState::Disconnected;
        panel.session = None;
        panel.commands = None;
        panel.sending = false;
        panel.recording = false;
        panel.capture_pending = false;
        panel.file_busy = panel.exporting;
        panel.log.push_marker(
            SerialTimestamp::now(),
            &tr!(
                "workbench.workflow.serial_marker_suspended",
                port = active_port.port_name.as_str()
            ),
        );
        panel.status = tr!(
            "workbench.workflow.serial_status_suspended_for_flash",
            port = active_port.port_name.as_str()
        );
        let lease = SuspendedSerialLease {
            port: active_port,
            workspace_epoch: self.workspace_epoch,
            owner_task_id,
        };
        panel.suspended_for_flash = Some(lease.clone());
        cx.notify();
        Some((lease, waiting))
    }

    #[cfg(test)]
    pub(in crate::app) fn test_seed_connected_serial(
        &mut self,
        port: SerialPortInfo,
    ) -> (CancelToken, watch::Sender<bool>) {
        let panel = &mut self.serial_panel;
        if !panel.ports.contains(&port) {
            panel.ports.push(port.clone());
        }
        panel.generation = panel.generation.saturating_add(1);
        panel.selected = Some(port.clone());
        panel.state = SerialState::Connected;
        panel.status = tr!(
            "devices.serial.status_connected",
            port = port.port_name.as_str()
        );
        let cancel = CancelToken::new();
        let (done_tx, done_rx) = watch::channel(false);
        panel.session_cancel = Some(cancel.clone());
        panel.session_done = Some(done_rx);
        (cancel, done_tx)
    }

    #[cfg(test)]
    pub(in crate::app) fn test_complete_resumed_open(&mut self, resolved_port: SerialPortInfo) {
        let panel = &mut self.serial_panel;
        let current_gen = panel.generation;
        if let Some(cancel) = panel.session_cancel.take() {
            cancel.cancel();
        }
        panel.monitor = None;
        if panel.pending_resumed_marker_generation == Some(current_gen) {
            panel.pending_resumed_marker_generation = None;
            panel.log.push_marker(
                SerialTimestamp::now(),
                &tr!(
                    "workbench.workflow.serial_marker_resumed",
                    port = resolved_port.port_name.as_str()
                ),
            );
        }
        panel.status = tr!(
            "devices.serial.status_connected",
            port = resolved_port.port_name.as_str()
        );
        panel.selected = Some(resolved_port);
        panel.state = SerialState::Connected;
    }

    #[cfg(test)]
    pub(in crate::app) fn test_fail_resumed_open(&mut self, error_msg: impl Into<String>) {
        let panel = &mut self.serial_panel;
        if let Some(cancel) = panel.session_cancel.take() {
            cancel.cancel();
        }
        panel.monitor = None;
        panel.pending_resumed_marker_generation = None;
        panel.state = SerialState::Disconnected;
        panel.status = error_msg.into();
    }

    /// Resumes a previously suspended serial session by its PnP `device_id` (following COM alias
    /// reassignments and rejecting empty/ambiguous device identities).
    pub(in crate::app) fn resume_suspended_serial(
        &mut self,
        lease: &SuspendedSerialLease,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_epoch != lease.workspace_epoch {
            return;
        }
        if self.serial_panel.suspended_for_flash.as_ref() != Some(lease) {
            return;
        }
        self.serial_panel.suspended_for_flash = None;
        if self.serial_panel.state != SerialState::Disconnected || self.serial_panel.closing_window
        {
            return;
        }
        if lease.port.device_id.trim().is_empty() {
            self.serial_panel.status = tr!("devices.serial.err_missing_device_id").into();
            self.notices.error(self.serial_panel.status.clone());
            cx.notify();
            return;
        }
        self.serial_panel.selected = Some(lease.port.clone());
        self.start_serial_with_resume_marker(true, true, cx);
        if self.serial_panel.state == SerialState::Reconnecting {
            self.serial_panel.status = tr!(
                "workbench.workflow.serial_status_resuming_after_flash",
                device_id = lease.port.device_id.as_str()
            );
            cx.notify();
        }
    }

    fn start_serial_with_resume_marker(
        &mut self,
        reconnect: bool,
        insert_resumed_marker_on_open: bool,
        cx: &mut Context<Self>,
    ) {
        if self.esp_flash_running() {
            return;
        }
        self.install_serial_quit(cx);
        let panel = &mut self.serial_panel;
        if panel.state != SerialState::Disconnected || panel.closing_window {
            return;
        }
        let Some(selected) = panel.selected.clone() else {
            panel.status = tr!("devices.serial.err_select_port_first").into();
            self.notices.error(panel.status.clone());
            cx.notify();
            return;
        };
        let config = match SerialConfig::try_from(&panel.settings) {
            Ok(config) => config,
            Err(error) => {
                panel.status = error.into();
                self.notices.error(panel.status.clone());
                cx.notify();
                return;
            }
        };
        panel.cancel_scan();
        panel.generation += 1;
        let generation = panel.generation;
        panel.pending_resumed_marker_generation =
            insert_resumed_marker_on_open.then_some(generation);
        panel.state = if reconnect {
            SerialState::Reconnecting
        } else {
            SerialState::Connecting
        };
        panel.status = if reconnect {
            tr!(
                "devices.serial.status_waiting_device",
                device_id = selected.device_id.as_str()
            )
        } else {
            tr!(
                "devices.serial.status_connecting_port",
                port = selected.port_name.as_str()
            )
        };
        let cancel = CancelToken::new();
        panel.session_cancel = Some(cancel.clone());
        let (commands, capture) = mpsc::channel(2);
        panel.commands = Some(commands);
        let (updates, mut events) = mpsc::channel(32);
        let (done, waiting) = watch::channel(false);
        panel.session_done = Some(waiting);
        let job = self.runtime.handle().spawn(async move {
            let result = serial_worker(selected, config, reconnect, cancel, capture, updates).await;
            done.send_replace(true);
            result
        });
        panel.monitor = Some(cx.spawn(async move |this, cx| {
            // Limit work per GPUI update even when serial input saturates its queue.
            let mut batch = Vec::with_capacity(16);
            while events.recv_many(&mut batch, 16).await != 0 {
                if this
                    .update(cx, |this, cx| {
                        for update in batch.drain(..) {
                            match this.serial_panel.apply(generation, update) {
                                Some(Ok(message)) => this.notices.success(message),
                                Some(Err(message)) => this.notices.error(message),
                                None => {}
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(8))
                    .await;
            }
            let result = match job.await {
                Ok(result) => result,
                Err(error) => Err(SerialError {
                    kind: SerialErrorKind::Io,
                    message: error.to_string(),
                }),
            };
            let _ = this.update(cx, |this, cx| {
                let panel = &mut this.serial_panel;
                if panel.generation != generation {
                    return;
                }
                let retry = panel.state == SerialState::Connected
                    && result
                        .as_ref()
                        .is_err_and(|e| e.kind == SerialErrorKind::Disconnected);
                panel.state = SerialState::Disconnected;
                panel.session = None;
                panel.commands = None;
                panel.session_cancel = None;
                panel.session_done = None;
                panel.pending_resumed_marker_generation = None;
                panel.sending = false;
                panel.recording = false;
                panel.capture_pending = false;
                panel.file_busy = panel.exporting;
                panel.log.finish_stream();
                let failed = result.is_err();
                panel.status = match result {
                    Ok(()) => tr!("devices.serial.status_closed").into(),
                    Err(error) => error.message,
                };
                if retry {
                    let error = panel.status.clone();
                    this.serial_reconnect(cx);
                    this.serial_panel.status = format!("{error} · {}", this.serial_panel.status);
                }
                if failed {
                    this.notices.error(this.serial_panel.status.clone());
                } else {
                    this.notices.success(this.serial_panel.status.clone());
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn serial_send(
        &mut self,
        input: &str,
        mode: SerialFormat,
        newline: SerialNewline,
        cx: &mut Context<Self>,
    ) {
        let panel = &mut self.serial_panel;
        if panel.state != SerialState::Connected || panel.sending {
            return;
        }
        let Some(session) = panel.session.clone() else {
            return;
        };
        let bytes = match encode_send(input, mode, newline) {
            Ok(bytes) if !bytes.is_empty() => bytes,
            Ok(_) => return,
            Err(error) => {
                panel.status = error;
                self.notices.error(panel.status.clone());
                cx.notify();
                return;
            }
        };
        let Some(commands) = &panel.commands else {
            return;
        };
        match commands.try_send(SerialCommand::Write(session, bytes)) {
            Ok(()) => panel.sending = true,
            Err(_) => {
                panel.status = tr!("devices.serial.err_tx_queue_unavailable").into();
                self.notices.error(panel.status.clone());
            }
        }
        cx.notify();
    }

    pub(super) fn serial_start_recording(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !self.serial_panel.recording {
            self.serial_capture(SerialCommand::Start(path), cx);
        }
    }

    pub(super) fn serial_stop_recording(&mut self, cx: &mut Context<Self>) {
        if self.serial_panel.recording {
            self.serial_capture(SerialCommand::Stop, cx);
        }
    }

    fn serial_capture(&mut self, command: SerialCommand, cx: &mut Context<Self>) {
        let panel = &mut self.serial_panel;
        if panel.state != SerialState::Connected || panel.file_busy {
            return;
        }
        let Some(commands) = &panel.commands else {
            return;
        };
        match commands.try_send(command) {
            Ok(()) => {
                panel.capture_pending = true;
                panel.file_busy = true;
            }
            Err(_) => {
                panel.file_status = tr!("devices.serial.err_recorder_unavailable").into();
                self.notices.error(panel.file_status.clone());
            }
        }
        cx.notify();
    }

    pub(super) fn serial_export(
        &mut self,
        path: PathBuf,
        mode: SerialFormat,
        filter: String,
        cx: &mut Context<Self>,
    ) {
        self.install_serial_quit(cx);
        let epoch = self.workspace_epoch;
        let panel = &mut self.serial_panel;
        if panel.file_busy || panel.closing_window {
            return;
        }
        let snapshot = panel.log.clone();
        panel.exporting = true;
        panel.file_busy = true;
        let (done, waiting) = watch::channel(false);
        panel.export_done = Some(waiting);
        let cancel = CancelToken::new();
        panel.export_cancel = Some(cancel.clone());
        let job = self.runtime.handle().spawn(async move {
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    tr!("devices.serial.err_export_cancelled"),
                )),
                result = export_serial_log(path.clone(), snapshot, mode, filter) => result.map(|()| path),
            };
            done.send_replace(true);
            result
        });
        cx.spawn(async move |this, cx| {
            let result = job
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r.map_err(|e| e.to_string()));
            let _ = this.update(cx, |this, cx| {
                if this.workspace_epoch != epoch {
                    return;
                }
                let panel = &mut this.serial_panel;
                panel.export_done = None;
                panel.export_cancel = None;
                panel.exporting = false;
                panel.file_busy = panel.capture_pending;
                let failed = result.is_err();
                panel.file_status = match result {
                    Ok(path) => tr!("devices.serial.status_exported_to", path = path.display()),
                    Err(error) => tr!("devices.serial.export_failed", error = error),
                };
                if failed {
                    this.notices.error(panel.file_status.clone());
                } else {
                    this.notices.success(panel.file_status.clone());
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

pub(in crate::app) async fn await_serial_release(
    waiting: Vec<watch::Receiver<bool>>,
    cancel: &CancelToken,
    timeout_dur: Duration,
) -> Result<(), SerialReleaseError> {
    for mut done in waiting {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(SerialReleaseError::Cancelled),
            res = tokio::time::timeout(timeout_dur, done.wait_for(|closed| *closed)) => {
                match res {
                    Ok(Ok(_)) | Ok(Err(_)) => {}
                    Err(_) => return Err(SerialReleaseError::TimedOut),
                }
            }
        }
    }
    Ok(())
}

async fn reconnect_port(
    selected: &SerialPortInfo,
    cancel: &CancelToken,
) -> Result<SerialPortInfo, SerialError> {
    loop {
        let ports = enumerate_serial_ports(cancel.clone()).await?;
        if let Some(port) = find_device(&ports, selected).map_err(|message| SerialError {
            kind: SerialErrorKind::InvalidConfig,
            message: message.into(),
        })? {
            return Ok(port.clone());
        }
        tokio::select! {
            _ = cancel.cancelled() => return Err(SerialError {
                kind: SerialErrorKind::Cancelled,
                message: tr!("devices.serial.err_reconnect_cancelled").into(),
            }),
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
    }
}

async fn serial_worker(
    selected: SerialPortInfo,
    config: SerialConfig,
    reconnect: bool,
    cancel: CancelToken,
    commands: mpsc::Receiver<SerialCommand>,
    updates: mpsc::Sender<Update>,
) -> Result<(), SerialError> {
    let port = if reconnect {
        reconnect_port(&selected, &cancel).await?
    } else {
        selected
    };
    let (session, events) = open_serial(port.clone(), config, cancel.clone()).await?;
    if updates
        .send(Update::Opened(port, session.clone()))
        .await
        .is_err()
    {
        return session.close().await;
    }
    let mut capture = Capture::default();
    let mut display_gap = 0u64;
    let result = {
        let read = observe_stream(events, commands, &updates, &mut capture, &mut display_gap);
        tokio::pin!(read);
        tokio::select! {
            result = &mut read => {
                let closed = session.close().await;
                closed.and(result)
            }
            _ = cancel.cancelled() => {
                // The native producer publishes a final gap before closing its channel.
                match session.close().await {
                    Ok(()) => read.await,
                    Err(error) => Err(error),
                }
            }
        }
    };
    if display_gap != 0 {
        let _ = updates.send(Update::Gap(display_gap)).await;
    }
    capture.finish(&updates).await;
    result
}

#[derive(Default)]
struct Capture {
    recorder: Option<SerialRecorder>,
    pending: JoinSet<FileResult>,
    write: JoinSet<Result<Vec<u8>, SerialError>>,
}

enum FileResult {
    Opened(io::Result<(PathBuf, SerialRecorder)>),
    Closed(io::Result<RecordingSummary>),
}

impl Capture {
    fn command(&mut self, command: SerialCommand) {
        match command {
            SerialCommand::Write(session, bytes) => {
                self.write.spawn(async move {
                    session.write(bytes.clone()).await?;
                    Ok(bytes)
                });
            }
            SerialCommand::Start(path) => {
                self.pending.spawn(async move {
                    FileResult::Opened(
                        SerialRecorder::start(path.clone(), Default::default())
                            .await
                            .map(|recorder| (path, recorder)),
                    )
                });
            }
            SerialCommand::Stop => self.stop(),
        }
    }

    fn stop(&mut self) {
        if let Some(recorder) = self.recorder.take() {
            self.pending
                .spawn(async move { FileResult::Closed(recorder.finish().await) });
        }
    }

    fn complete(&mut self, result: Result<FileResult, tokio::task::JoinError>) -> Update {
        let message = match result {
            Ok(FileResult::Opened(Ok((path, recorder)))) => {
                self.recorder = Some(recorder);
                Ok(tr!(
                    "devices.serial.status_recording_rx_to",
                    path = path.display()
                ))
            }
            Ok(FileResult::Closed(Ok(summary))) => Ok(tr!(
                "devices.serial.status_recording_finished",
                written = summary.written_bytes,
                dropped = summary.dropped_bytes,
                expired = summary.expired_bytes
            )),
            Ok(FileResult::Opened(Err(error)) | FileResult::Closed(Err(error))) => {
                Err(tr!("devices.serial.status_recording_failed", error = error))
            }
            Err(error) => Err(tr!(
                "devices.serial.status_recording_task_failed",
                error = error
            )),
        };
        Update::Capture {
            active: self.recorder.is_some(),
            message,
        }
    }

    async fn finish(&mut self, updates: &mpsc::Sender<Update>) {
        if let Some(result) = self.write.join_next().await {
            let _ = updates.send(write_update(result)).await;
        }
        // A start may still be creating its directory when the port disappears.
        loop {
            self.stop();
            let Some(result) = self.pending.join_next().await else {
                break;
            };
            let update = self.complete(result);
            let _ = updates.send(update).await;
        }
    }
}

fn write_update(result: Result<Result<Vec<u8>, SerialError>, tokio::task::JoinError>) -> Update {
    Update::Written(
        result
            .map_err(|e| e.to_string())
            .and_then(|r| r.map_err(|e| e.to_string()))
            .map(|bytes| (SerialTimestamp::now(), bytes)),
    )
}

async fn observe_stream(
    mut events: mpsc::Receiver<SerialEvent>,
    mut commands: mpsc::Receiver<SerialCommand>,
    updates: &mpsc::Sender<Update>,
    capture: &mut Capture,
    display_gap: &mut u64,
) -> Result<(), SerialError> {
    let mut commands_open = true;
    loop {
        tokio::select! {
            command = commands.recv(), if commands_open => match command {
                Some(command) => capture.command(command),
                None => commands_open = false,
            },
            Some(result) = capture.pending.join_next(), if !capture.pending.is_empty() => {
                let _ = updates.send(capture.complete(result)).await;
            }
            Some(result) = capture.write.join_next(), if !capture.write.is_empty() => {
                let _ = updates.send(write_update(result)).await;
            }
            Ok(slot) = updates.reserve(), if *display_gap > 0 && !updates.is_closed() => {
                slot.send(Update::Gap(std::mem::take(display_gap)));
            }
            event = events.recv() => match event {
                None => return Ok(()),
                Some(SerialEvent::Disconnected(error)) => return Err(error),
                Some(SerialEvent::Gap { dropped_bytes }) => {
                    if let Some(recorder) = &mut capture.recorder {
                        recorder.record_gap(dropped_bytes);
                    }
                    *display_gap = display_gap.saturating_add(dropped_bytes);
                }
                Some(SerialEvent::Received { bytes, received_at, .. }) => {
                    if let Some(recorder) = &mut capture.recorder && recorder.record(&bytes).is_err() {
                        // finish() supplies the underlying disk error.
                        capture.stop();
                    }
                    // The native read time is the displayed time. This single Tokio
                    // consumer timestamps the observation order of both RX and confirmed TX.
                    let at = SerialTimestamp { wall_time: received_at, monotonic: std::time::Instant::now() };
                    let len = bytes.len() as u64;
                    let recording_dropped = capture.recorder.as_ref().map(SerialRecorder::dropped_bytes);
                    match updates.try_send(Update::Received { gap: *display_gap, at, bytes, recording_dropped }) {
                        Ok(()) => *display_gap = 0,
                        Err(mpsc::error::TrySendError::Full(_)) => *display_gap = display_gap.saturating_add(len),
                        Err(mpsc::error::TrySendError::Closed(_)) => {}
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
