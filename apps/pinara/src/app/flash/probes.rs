use super::*;
use crate::app::ResultsTab;
use gpui_kit::{FontWeight, MouseButton, SharedString, Window, px, rems};
use pinara_core::{
    ConnectedProbe, DeviceBackendPreference, LocalProjectConfig, ProbeKind, WorkspaceEpoch,
};
use pinara_engine::debug::DebugMode;
use pinara_engine::flash::{ActiveDeviceLease, ProbeInventory, ProbeResolution, enumerate_probes};
use pinara_engine::persistence::LocalProjectConfigStore;
use std::time::Duration;
use tokio::sync::oneshot;

use crate::icons::PinaraIcon;
use crate::ui::Tag;

#[cfg(test)]
pub(crate) type ProbeEnumeratorOverride = std::sync::Arc<
    dyn Fn() -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<ProbeInventory, String>> + Send>,
        > + Send
        + Sync,
>;

#[derive(Debug, Clone)]
pub(in crate::app) enum PendingProbeAction {
    Flash,
    ProbeCheck,
    Debug(DebugMode),
    OpenStLinkMaintenance,
    Workflow(WorkflowRunId, Box<BuildArtifact>),
}

#[derive(Debug, Clone)]
pub(in crate::app) struct ProbePickerModalState {
    pub workspace_epoch: WorkspaceEpoch,
    pub choices: Vec<ConnectedProbe>,
    pub selected_index: usize,
    pub pending_action: Option<PendingProbeAction>,
}

/// Only live target reads supply this information. A USB descriptor or a project
/// part number by itself cannot establish which MCU is wired to a probe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BoardIdentity {
    pub device_id: Option<String>,
    pub flash_kib: Option<u32>,
    pub(super) name: Option<String>,
}

impl BoardIdentity {
    pub(super) fn device(id: &str, flash_kib: Option<u32>, name: Option<String>) -> Self {
        Self {
            device_id: Some(id.to_owned()),
            flash_kib,
            name,
        }
    }

    pub(super) fn from_cube(target: &pinara_core::ObservedStLinkTarget) -> Self {
        Self::device(
            &target.device_id,
            target.flash_size_kib,
            target.device_name.clone(),
        )
    }

    pub(super) fn from_openocd(parsed: &pinara_core::ParsedOpenOcdOutput) -> Option<Self> {
        let id = parsed.device_id.clone();
        let name = if id.is_none() {
            Some(format!("DPIDR {}", parsed.swd_dpidr.as_ref()?))
        } else {
            None
        };
        Some(Self {
            device_id: id,
            flash_kib: parsed.flash_size_kib,
            name,
        })
    }

    pub(super) fn label(&self) -> String {
        let mut fields = Vec::new();
        if let Some(name) = &self.name {
            fields.push(name.clone());
        }
        if let Some(id) = &self.device_id {
            fields.push(format!("ID {id}"));
        }
        if let Some(kib) = self.flash_kib {
            fields.push(format!("{kib} KiB"));
        }
        fields.join(" · ")
    }
}

#[derive(Default)]
pub(in crate::app) struct ProbeList {
    pub(in crate::app) inventory: Option<ProbeInventory>,
    boards: Vec<(ProbeSelector, BoardIdentity)>,
    waiters: Vec<oneshot::Sender<Result<(), String>>>,
    watch: Option<Task<()>>,
    #[cfg(test)]
    enumerator_override: Option<ProbeEnumeratorOverride>,
    pub(super) local_config: LocalProjectConfig,
    pub(super) local_config_loaded: bool,
    pub(super) local_config_blocked_error: Option<String>,
    pub(super) probe_edited_before_load: bool,
    pub(super) backend_edited_before_load: bool,
    cancel: Option<CancelToken>,
    pub(super) error: Option<String>,
    pub(super) modal: Option<ProbePickerModalState>,
}

impl ProbeList {
    fn replace_inventory(&mut self, inventory: ProbeInventory) {
        self.boards.retain(|(selector, _)| {
            selector.raw_serial_str().is_some()
                && inventory.probes.iter().filter(|p| *p == selector).count() == 1
        });
        self.inventory = Some(inventory);
    }

    pub(super) fn forget_board(&mut self, selector: &ProbeSelector) {
        self.boards.retain(|(probe, _)| probe != selector);
    }

    pub(super) fn record_board(&mut self, selector: ProbeSelector, board: BoardIdentity) {
        self.forget_board(&selector);
        if self
            .inventory
            .as_ref()
            .is_some_and(|inv| inv.probes.contains(&selector))
        {
            self.boards.push((selector, board));
        }
    }
}

impl Drop for ProbeList {
    fn drop(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
    }
}

impl PinaraWorkbench {
    /// Loads `<workspace>/.pinara/local.toml` in the background.
    pub(in crate::app) fn load_local_device_context(
        &mut self,
        root: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let probes = &mut self.flash_panel.probes;
        probes.local_config = LocalProjectConfig::default();
        probes.local_config_loaded = false;
        probes.local_config_blocked_error = None;
        probes.probe_edited_before_load = false;
        probes.backend_edited_before_load = false;

        let epoch = self.workspace_epoch;
        let handle = self.runtime.handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.spawn(async move {
            let local_res = LocalProjectConfigStore::for_workspace(&root).load().await;
            let _ = tx.send(local_res);
        });
        cx.spawn(async move |this, cx| {
            let Ok(local_res) = rx.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.workspace_epoch != epoch {
                    return;
                }
                this.flash_panel.probes.local_config_loaded = true;
                match local_res {
                    Ok(loaded) => {
                        this.flash_panel.probes.local_config_blocked_error = None;
                        let had_probe_edit = this.flash_panel.probes.probe_edited_before_load;
                        let had_backend_edit = this.flash_panel.probes.backend_edited_before_load;
                        if !had_probe_edit {
                            this.flash_panel.probes.local_config.probe = loaded.config.probe;
                            this.flash_panel.probes.local_config.probe_serial =
                                loaded.config.probe_serial;
                        }
                        if !had_backend_edit {
                            this.flash_panel.probes.local_config.backend_override =
                                loaded.config.backend_override;
                        }
                        if had_probe_edit || had_backend_edit {
                            this.persist_local_device_config(cx);
                        }
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        this.flash_panel.probes.local_config_blocked_error = Some(msg.clone());
                        this.flash_panel.warning = Some(msg);
                    }
                }
                this.auto_detect_board(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(in crate::app) fn persist_local_device_config(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.workspace_root_path().map(PathBuf::from) else {
            return;
        };
        if let Some(blocked) = self.flash_panel.probes.local_config_blocked_error.clone() {
            self.flash_panel.warning = Some(blocked);
            cx.notify();
            return;
        }
        if !self.flash_panel.probes.local_config_loaded {
            // Defer disk commit until initial read completes so we never overwrite a corrupt or
            // future-schema file or drop unloaded fields.
            return;
        }
        let epoch = self.workspace_epoch;
        let cfg = self.flash_panel.probes.local_config.clone();
        let store = LocalProjectConfigStore::for_workspace(&root);
        let seq = store.enqueue_save(cfg);
        let handle = self.runtime.handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.spawn(async move {
            let res = store.flush_enqueued(seq).await;
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            let Ok(res) = rx.await else {
                return;
            };
            if let Err(err) = res {
                let _ = this.update(cx, |this, cx| {
                    if this.workspace_epoch == epoch {
                        let msg = err.to_string();
                        if matches!(
                            err,
                            pinara_core::PinaraError::ConfigCorrupted { .. }
                                | pinara_core::PinaraError::UnsupportedSchemaVersion { .. }
                        ) {
                            this.flash_panel.probes.local_config_blocked_error = Some(msg.clone());
                        }
                        this.flash_panel.warning = Some(msg);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub(in crate::app) fn bind_workspace_probe(
        &mut self,
        selector: ProbeSelector,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if !self.flash_panel.probes.local_config_loaded {
            self.flash_panel.probes.probe_edited_before_load = true;
        }
        self.flash_panel.probes.local_config.set_probe(&selector);
        self.persist_local_device_config(cx);
        if let (Some(win), Some(sn)) = (window, selector.raw_serial_str().map(str::to_owned)) {
            let kind = selector.probe_kind;
            self.update_app_settings(
                |settings| {
                    settings.probe_serials.insert(kind, sn);
                },
                win,
                cx,
            );
        }
        cx.notify();
    }

    pub(in crate::app) fn set_local_backend_preference(
        &mut self,
        pref: DeviceBackendPreference,
        cx: &mut Context<Self>,
    ) {
        if !self.flash_panel.probes.local_config_loaded {
            self.flash_panel.probes.backend_edited_before_load = true;
        }
        let project = self
            .cmake_project
            .project_config
            .device
            .as_ref()
            .and_then(|d| d.backend)
            .unwrap_or_default();
        self.flash_panel.probes.local_config.backend_override = (pref != project).then_some(pref);
        self.persist_local_device_config(cx);
        cx.notify();
    }

    /// Triggers or joins a single shared non-intrusive USB probe enumeration for both the Flash
    /// panel and the top-bar workflow pipeline (`W2-01` / Item 4).
    pub(in crate::app) fn refresh_probes_shared(
        &mut self,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<(), String>> {
        let (tx, rx) = oneshot::channel();
        let list = &mut self.flash_panel.probes;
        list.waiters.push(tx);
        if list.cancel.is_some() {
            return rx;
        }
        let epoch = self.workspace_epoch;
        let cancel = CancelToken::new();
        list.cancel = Some(cancel.clone());
        list.inventory = None;
        list.error = None;
        #[cfg(test)]
        let test_override = list.enumerator_override.clone();
        let job = self.runtime.handle().spawn(async move {
            #[cfg(test)]
            if let Some(ov) = test_override {
                return tokio::select! {
                    _ = cancel.cancelled() => None,
                    result = ov() => Some(result),
                };
            }
            tokio::select! {
                _ = cancel.cancelled() => None,
                result = enumerate_probes() => Some(result),
            }
        });
        cx.spawn(async move |this, cx| {
            let result = match job.await {
                Ok(Some(result)) => result,
                Ok(None) => return,
                Err(err) => Err(err.to_string()),
            };
            let _ = this.update(cx, |this, cx| {
                let list = &mut this.flash_panel.probes;
                if this.workspace_epoch != epoch {
                    return;
                }
                list.cancel = None;
                let notify_res = match result {
                    Ok(mut inventory) => {
                        reconcile_self_leased_probes(
                            &mut inventory,
                            &this.runtime.device_locks().active_leases(),
                        );
                        if !inventory.warnings.is_empty() {
                            list.error = Some(
                                inventory
                                    .warnings
                                    .iter()
                                    .map(|(_, error)| error.as_str())
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                            );
                        }
                        list.replace_inventory(inventory);
                        Ok(())
                    }
                    Err(err) => {
                        list.boards.clear();
                        list.error = Some(err.clone());
                        Err(err)
                    }
                };
                for waiter in list.waiters.drain(..) {
                    let _ = waiter.send(notify_res.clone());
                }
                this.auto_detect_board(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
        rx
    }

    pub(in crate::app) fn refresh_probes(&mut self, cx: &mut Context<Self>) {
        self.watch_stlink_connections(cx);
        if self.flash_panel.probe_check.cancel.is_some()
            || self.flash_panel.is_running()
            || self.debug_panel.has_active_session()
            || self.flash_panel.maintenance_modal.is_some()
        {
            return;
        }
        if let Ok(probe) = self.active_probe_selector() {
            self.flash_panel.probes.forget_board(&probe);
        }
        drop(self.refresh_probes_shared(cx));
    }

    fn watch_stlink_connections(&mut self, cx: &mut Context<Self>) {
        if self.flash_panel.probes.watch.is_some()
            || !matches!(
                self.results_tab,
                Some(ResultsTab::Flash | ResultsTab::Debug)
            )
        {
            return;
        }
        #[cfg(test)]
        if self.flash_panel.probes.enumerator_override.is_some() {
            return;
        }
        let runtime = self.runtime.handle();
        let epoch = self.workspace_epoch;
        self.flash_panel.probes.watch = Some(cx.spawn(async move |this, cx| {
            let mut previous = None;
            loop {
                let snapshot = runtime
                    .spawn(pinara_engine::flash::usb_probes::stlink_usb_addresses())
                    .await;
                let keep =
                    this.update(cx, |this, cx| {
                        if this.workspace_epoch != epoch {
                            return false;
                        }
                        if !matches!(
                            this.results_tab,
                            Some(ResultsTab::Flash | ResultsTab::Debug)
                        ) || this.cmake_project.project_config.build.is_esp_idf()
                            || !this.settings_ui.config.embedded_module_enabled
                        {
                            this.flash_panel.probes.watch = None;
                            return false;
                        }
                        if let Ok(Ok(current)) = snapshot
                            && !this.probe_selection_locked()
                            && this.flash_panel.maintenance_modal.is_none()
                            && this.flash_panel.probes.cancel.is_none()
                            && this.cmake_project.trust_state.is_trusted()
                        {
                            let changed =
                                match &previous {
                                    Some(old) => old != &current,
                                    None => this.flash_panel.probes.inventory.as_ref().is_some_and(
                                        |inv| {
                                            inv.probes
                                                .iter()
                                                .filter(|p| p.probe_kind == ProbeKind::StLink)
                                                .count()
                                                != current.len()
                                        },
                                    ),
                                };
                            previous = Some(current);
                            if changed {
                                this.flash_panel.probes.boards.clear();
                                this.refresh_probes(cx);
                            }
                        }
                        true
                    });
                if !matches!(keep, Ok(true)) {
                    break;
                }
                cx.background_executor().timer(Duration::from_secs(2)).await;
            }
        }));
    }

    pub(in crate::app) fn is_single_probe_of_kind(&self, kind: ProbeKind) -> bool {
        self.flash_panel
            .probes
            .inventory
            .as_ref()
            .is_some_and(|inv| {
                inv.probes.iter().filter(|p| p.probe_kind == kind).count() == 1
                    && !inv.has_unavailable(kind)
            })
    }

    #[cfg(test)]
    pub(in crate::app) fn store_probe_inventory(&mut self, inventory: ProbeInventory) {
        let list = &mut self.flash_panel.probes;
        list.cancel = None;
        list.error = (!inventory.warnings.is_empty()).then(|| {
            inventory
                .warnings
                .iter()
                .map(|(_, error)| error.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        });
        list.replace_inventory(inventory);
    }

    #[cfg(test)]
    pub(crate) fn set_test_probe_inventory(&mut self, inventory: ProbeInventory) {
        let inv_for_override = inventory.clone();
        self.flash_panel.probes.enumerator_override = Some(std::sync::Arc::new(move || {
            let cloned = inv_for_override.clone();
            Box::pin(async move { Ok(cloned) })
        }));
        self.store_probe_inventory(inventory);
    }

    #[cfg(test)]
    pub(crate) fn set_test_probe_enumerator(&mut self, enumerator: ProbeEnumeratorOverride) {
        let list = &mut self.flash_panel.probes;
        list.enumerator_override = Some(enumerator);
        list.inventory = None;
        list.error = None;
    }

    /// Evaluates connected USB probes against `.pinara/local.toml` and legacy profile constraints.
    pub(in crate::app) fn workspace_probe_resolution(
        &self,
    ) -> Result<ProbeResolution, &'static str> {
        let list = &self.flash_panel.probes;
        if list.cancel.is_some() {
            return Err(tr!("devices.flash.reading_probes"));
        }
        let inventory = list
            .inventory
            .as_ref()
            .ok_or(tr!("devices.flash.refresh_required"))?;
        let legacy_pinned_kind = self
            .cmake_project
            .project_config
            .device
            .as_ref()
            .and_then(|d| d.legacy_pinned_probe_kind());
        let local = &list.local_config;
        let local_remembered = local.remembered_selector().or_else(|| {
            let serial = local.probe_serial.as_deref()?;
            let mut matches = inventory.connected.iter().filter(|p| {
                p.selector
                    .raw_serial_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case(serial))
            });
            let first = matches.next()?;
            matches.next().is_none().then(|| first.selector.clone())
        });
        Ok(inventory.resolve_workspace_probe(
            legacy_pinned_kind,
            local_remembered.as_ref(),
            &self.settings_ui.config.probe_serials,
        ))
    }

    pub(crate) fn active_probe_selector(&self) -> Result<ProbeSelector, &'static str> {
        match self.workspace_probe_resolution()? {
            ProbeResolution::Selected(conn) => Ok(conn.selector),
            ProbeResolution::NeedsUserChoice(_) => Err(tr!("devices.flash.choose_probe")),
            ProbeResolution::NoneConnected => Err(tr!("devices.flash.no_probe")),
            ProbeResolution::AmbiguousDuplicateSerial => Err(tr!("devices.flash.duplicate_serial")),
        }
    }

    pub(crate) fn cmake_panel_probe_summary(&self) -> String {
        match self.workspace_probe_resolution() {
            Ok(ProbeResolution::Selected(conn)) => {
                if let Some(chip) = self.active_target_chip() {
                    let tier = DeviceBackendRouter::route(
                        &chip,
                        &conn.selector,
                        DeviceOperationKind::Flash,
                        self.effective_backend_preference(),
                    )
                    .map(|r| r.support_tier)
                    .unwrap_or_else(|_| {
                        chip.support_tier_for(conn.selector.probe_kind, DeviceBackendKind::OpenOcd)
                    });
                    format!("{} · {}", conn.display_label(), tier.label())
                } else {
                    conn.display_label()
                }
            }
            Ok(ProbeResolution::NeedsUserChoice(list)) => {
                format!("{} ({})", tr!("devices.flash.choose_probe"), list.len())
            }
            Ok(ProbeResolution::NoneConnected) => tr!("devices.flash.no_probe").to_owned(),
            Ok(ProbeResolution::AmbiguousDuplicateSerial) => {
                tr!("devices.flash.duplicate_serial").to_owned()
            }
            Err(msg) => msg.to_owned(),
        }
    }

    pub(crate) fn status_bar_device_probe_summary(&self) -> Option<(Option<String>, String, bool)> {
        if self.workspace.is_none() || self.cmake_project.project_config.build.is_esp_idf() {
            return None;
        }
        let chip = self.active_target_chip();
        let chip_short = chip.as_ref().map(|c| c.chip_name.clone());
        let (short, detail, warning) = match self.workspace_probe_resolution() {
            Ok(ProbeResolution::Selected(conn)) => {
                let label = match &chip_short {
                    Some(cn) => format!("{cn} · {}", conn.selector.probe_kind.label()),
                    None => conn.selector.probe_kind.label().to_owned(),
                };
                (Some(label), self.cmake_panel_probe_summary(), false)
            }
            Ok(ProbeResolution::NeedsUserChoice(_)) => (
                Some(tr!("devices.flash.choose_probe").to_owned()),
                self.cmake_panel_probe_summary(),
                true,
            ),
            Ok(ProbeResolution::AmbiguousDuplicateSerial) => (
                Some(tr!("devices.flash.duplicate_serial").to_owned()),
                self.cmake_panel_probe_summary(),
                true,
            ),
            Ok(ProbeResolution::NoneConnected) => {
                let no_probe = tr!("panels.status_bar.device_no_probe_short");
                let label = match &chip_short {
                    Some(cn) => format!("{cn} · {no_probe}"),
                    None => no_probe.to_owned(),
                };
                (Some(label), self.cmake_panel_probe_summary(), false)
            }
            Err(msg) => {
                let detail = match &chip {
                    Some(c) => format!("{} · {msg}", c.display_name),
                    None => msg.to_owned(),
                };
                (chip_short, detail, false)
            }
        };
        let tooltip = tr!("panels.status_bar.device_probe_tooltip", detail = detail);
        Some((short, tooltip, warning))
    }

    /// Resolves the active probe or opens the lightweight Multi-Probe Picker Modal if `>= 2`
    /// probes are connected without a matching `.pinara/local.toml` binding (§5.1).
    pub(in crate::app) fn ensure_probe_or_prompt(
        &mut self,
        pending: PendingProbeAction,
        cx: &mut Context<Self>,
    ) -> Option<ProbeSelector> {
        match self.workspace_probe_resolution() {
            Ok(ProbeResolution::Selected(conn)) => Some(conn.selector),
            Ok(ProbeResolution::NeedsUserChoice(choices)) => {
                let selected_index = ProbeInventory::preselected_choice_index(
                    &choices,
                    &self.settings_ui.config.probe_serials,
                );
                self.flash_panel.probes.modal = Some(ProbePickerModalState {
                    workspace_epoch: self.workspace_epoch,
                    choices,
                    selected_index,
                    pending_action: Some(pending),
                });
                cx.notify();
                None
            }
            Ok(ProbeResolution::NoneConnected) => {
                self.flash_panel.warning = Some(tr!("devices.flash.no_probe").to_owned());
                cx.notify();
                None
            }
            Ok(ProbeResolution::AmbiguousDuplicateSerial) => {
                self.flash_panel.warning = Some(tr!("devices.flash.duplicate_serial").to_owned());
                cx.notify();
                None
            }
            Err(msg) => {
                self.flash_panel.warning = Some(msg.to_owned());
                cx.notify();
                None
            }
        }
    }

    pub(crate) fn is_probe_picker_modal_open(&self) -> bool {
        self.flash_panel.probes.modal.is_some()
    }

    pub(crate) fn dismiss_probe_picker_modal(&mut self, cx: &mut Context<Self>) {
        if let Some(modal) = self.flash_panel.probes.modal.take() {
            if let Some(PendingProbeAction::Workflow(id, _)) = modal.pending_action
                && self
                    .workflow_state
                    .active_run
                    .as_ref()
                    .is_some_and(|r| r.identity.run_id == id)
            {
                self.cancel_workflow_intent(cx);
            }
            cx.notify();
        }
    }

    pub(in crate::app) fn confirm_probe_picker_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(modal) = self.flash_panel.probes.modal.take() else {
            return;
        };
        if modal.workspace_epoch != self.workspace_epoch {
            cx.notify();
            return;
        }
        let Some(chosen) = modal.choices.get(modal.selected_index).cloned() else {
            cx.notify();
            return;
        };
        self.bind_workspace_probe(chosen.selector, Some(window), cx);
        if let Some(action) = modal.pending_action {
            match action {
                PendingProbeAction::Workflow(id, artifact) => {
                    self.dispatch_verified_stm32_device_step(id, *artifact, window, cx);
                }
                PendingProbeAction::Flash => self.start_flash(window, cx),
                PendingProbeAction::ProbeCheck => self.start_probe_check(window, cx),
                PendingProbeAction::Debug(mode) => self.start_debug(mode, window, cx),
                PendingProbeAction::OpenStLinkMaintenance => {
                    self.open_stlink_maintenance_modal(window, cx)
                }
            }
        }
    }

    pub(super) fn active_board(&self) -> Option<&BoardIdentity> {
        let probe = self.active_probe_selector().ok()?;
        self.flash_panel
            .probes
            .boards
            .iter()
            .find_map(|(p, board)| (*p == probe).then_some(board))
    }

    pub(super) fn detected_boards(&self) -> Vec<(ProbeSelector, String)> {
        let list = &self.flash_panel.probes;
        let Some(inventory) = &list.inventory else {
            return Vec::new();
        };
        let pinned = self
            .cmake_project
            .project_config
            .device
            .as_ref()
            .and_then(|d| d.legacy_pinned_probe_kind());
        list.boards
            .iter()
            .filter(|(selector, _)| {
                pinned.is_none_or(|kind| selector.probe_kind == kind)
                    && inventory.probes.contains(selector)
                    && inventory
                        .validate_unique_addressing(selector, DeviceBackendKind::OpenOcd, false)
                        .is_ok()
            })
            .map(|(selector, board)| (selector.clone(), board.label()))
            .collect()
    }

    fn probe_selection_locked(&self) -> bool {
        self.flash_panel.is_running()
            || self.flash_panel.probe_check.cancel.is_some()
            || self.debug_panel.has_active_session()
            || self.is_workflow_running()
    }

    #[inline(never)]
    pub(super) fn render_board_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let boards = self.detected_boards();
        let active = self.active_probe_selector().ok();
        let label = boards
            .iter()
            .find(|(probe, _)| Some(probe) == active.as_ref())
            .map(|(_, label)| label.clone())
            .unwrap_or_else(|| {
                if boards.is_empty() {
                    tr!("devices.flash.no_board").to_owned()
                } else {
                    tr!("devices.flash.select_board").to_owned()
                }
            });
        let hint = if boards.is_empty()
            && self
                .flash_panel
                .probes
                .inventory
                .as_ref()
                .is_some_and(|inv| inv.has_unavailable(ProbeKind::StLink))
        {
            tr!("devices.flash.stlink_unavailable_hint")
        } else {
            tr!("devices.flash.board_hint")
        };
        let view = cx.entity();
        let epoch = self.workspace_epoch;
        ui::select_button("flash-board")
            .small()
            .compact()
            .icon(PinaraIcon::Chip)
            .dropdown_caret(!boards.is_empty())
            .disabled(boards.is_empty() || self.probe_selection_locked())
            .label(label)
            .tooltip(hint)
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                menu = ui::choice_menu(menu);
                for (selector, name) in &boards {
                    let view = view.clone();
                    let probe = selector.clone();
                    let label = format!("{} · {}", name, probe.display_label());
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .checked(Some(&probe) == active.as_ref())
                            .on_click(move |_, window, cx| {
                                view.update(cx, |wb, cx| {
                                    if wb.workspace_epoch == epoch
                                        && !wb.probe_selection_locked()
                                        && wb.detected_boards().iter().any(|(p, _)| *p == probe)
                                    {
                                        wb.bind_workspace_probe(probe.clone(), Some(window), cx);
                                    }
                                })
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    #[inline(never)]
    pub(super) fn render_probe_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let list = &self.flash_panel.probes;
        let refresh = Button::new("flash-refresh-probes")
            .small()
            .label(tr!("devices.flash.refresh_probes"))
            .disabled(list.cancel.is_some() || self.probe_selection_locked())
            .on_click(cx.listener(|this, _, _, cx| {
                this.flash_panel.probes.boards.clear();
                this.refresh_probes(cx);
            }));

        let mut row = h_flex().gap_1().items_center().child(refresh);
        let legacy_pinned_kind = self
            .cmake_project
            .project_config
            .device
            .as_ref()
            .and_then(|d| d.legacy_pinned_probe_kind());

        let mut choices: Vec<(ConnectedProbe, bool)> = Vec::new();
        let mut can_choose = false;
        if let Some(inventory) = &list.inventory {
            let source: Vec<ConnectedProbe> = if !inventory.connected.is_empty() {
                inventory.connected.clone()
            } else {
                inventory
                    .probes
                    .iter()
                    .map(|sel| ConnectedProbe {
                        selector: sel.clone(),
                        vendor_id: 0,
                        product_id: 0,
                        product_name: None,
                        container_id: None,
                        usb_topology_key: None,
                        interfaces: Vec::new(),
                        associated_com_ports: Vec::new(),
                    })
                    .collect()
            };
            let eligible_for_check = source.clone();
            for conn in source {
                if legacy_pinned_kind.is_some_and(|k| conn.selector.probe_kind != k) {
                    continue;
                }
                let usable =
                    ProbeInventory::is_choice_uniquely_addressable(&conn, &eligible_for_check)
                        || (conn.selector.raw_serial_str().is_none()
                            && !inventory.has_unavailable(conn.selector.probe_kind)
                            && eligible_for_check
                                .iter()
                                .filter(|p| p.selector.probe_kind == conn.selector.probe_kind)
                                .count()
                                == 1);
                choices.push((conn, usable));
            }
            can_choose = choices.len() > 1
                || (!choices.is_empty()
                    && (inventory.has_unavailable(ProbeKind::StLink)
                        || inventory.has_unavailable(ProbeKind::CmsisDap)));
        }

        let resolution = self.workspace_probe_resolution();
        let (label, picked_key) = match &resolution {
            Ok(ProbeResolution::Selected(conn)) => {
                (conn.display_label(), Some(conn.selector.match_key()))
            }
            Ok(ProbeResolution::NeedsUserChoice(_)) => {
                (tr!("devices.flash.choose_probe").to_owned(), None)
            }
            Ok(ProbeResolution::NoneConnected) => (tr!("devices.flash.no_probe").to_owned(), None),
            Ok(ProbeResolution::AmbiguousDuplicateSerial) => {
                (tr!("devices.flash.duplicate_serial").to_owned(), None)
            }
            Err(message) => ((*message).to_owned(), None),
        };

        let view = cx.entity();
        let epoch = self.workspace_epoch;
        row = row.child(
            ui::select_button("flash-probe")
                .small()
                .compact()
                .dropdown_caret(can_choose)
                .disabled(!can_choose || self.probe_selection_locked())
                .label(label)
                .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                    menu = ui::choice_menu(menu);
                    for (conn, usable) in &choices {
                        let view = view.clone();
                        let selector = conn.selector.clone();
                        let is_checked = picked_key.as_ref() == Some(&selector.match_key());
                        menu = menu.item(
                            PopupMenuItem::new(conn.display_label())
                                .disabled(!usable)
                                .checked(is_checked)
                                .on_click(move |_, window, cx| {
                                    let sel = selector.clone();
                                    view.update(cx, |wb, cx| {
                                        if wb.workspace_epoch == epoch {
                                            wb.bind_workspace_probe(sel, Some(window), cx);
                                            wb.auto_detect_board(cx);
                                        }
                                    })
                                }),
                        );
                    }
                    menu
                }),
        );
        row.into_any_element()
    }

    /// Lightweight modal prompting the user to select one physical USB probe when `>= 2` probes
    /// are attached without a matching `.pinara/local.toml` preference (§5.1).
    #[inline(never)]
    pub(crate) fn render_probe_picker_modal(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let modal = self.flash_panel.probes.modal.as_ref()?;
        let theme = cx.theme();
        let bg = theme.popover;
        let border_color = theme.border;
        let muted_fg = theme.muted_foreground;
        let accent_bg = theme.accent;
        let secondary_bg = theme.secondary;

        let mut list = v_flex().w_full().gap_1p5();
        for (idx, conn) in modal.choices.iter().enumerate() {
            let selected = idx == modal.selected_index;
            let row_id = SharedString::from(format!("probe-modal-option-{idx}"));
            let kind_badge = Tag::info().xsmall().child(conn.selector.probe_kind.label());
            let vid_pid = (conn.vendor_id != 0)
                .then(|| format!("USB {:04X}:{:04X}", conn.vendor_id, conn.product_id));
            let row_btn = Button::new(row_id)
                .outline()
                .small()
                .w_full()
                .when(selected, |b| b.bg(accent_bg).border_color(theme.primary))
                .when(!selected, |b| b.bg(secondary_bg))
                .on_click(cx.listener(move |wb, _, _, cx| {
                    if let Some(m) = wb.flash_panel.probes.modal.as_mut() {
                        m.selected_index = idx;
                        cx.notify();
                    }
                }))
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .justify_between()
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_2()
                                .items_center()
                                .child(kind_badge)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(rems(12.5 / 16.))
                                        .child(conn.display_label()),
                                ),
                        )
                        .when_some(vid_pid, |el, vp| {
                            el.child(
                                div()
                                    .text_size(rems(11.5 / 16.))
                                    .text_color(muted_fg)
                                    .child(vp),
                            )
                        }),
                );
            list = list.child(row_btn);
        }

        let card = v_flex()
            .id("probe-picker-modal-card")
            .w(px(500.))
            .max_w(px(560.))
            .rounded(px(12.))
            .border_1()
            .border_color(border_color)
            .bg(bg)
            .shadow_lg()
            .p_5()
            .gap_3()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(PinaraIcon::Chip.sized(16.).text_color(theme.primary))
                            .child(
                                div()
                                    .text_size(rems(14.5 / 16.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(tr!("devices.flash.probe_modal_title")),
                            ),
                    )
                    .child(
                        Button::new("probe-modal-close")
                            .ghost()
                            .with_size(px(24.))
                            .icon(PinaraIcon::Close)
                            .on_click(cx.listener(|wb, _, _, cx| {
                                wb.dismiss_probe_picker_modal(cx);
                            })),
                    ),
            )
            .child(
                div()
                    .text_size(rems(12.5 / 16.))
                    .text_color(muted_fg)
                    .child(tr!("devices.flash.probe_modal_desc")),
            )
            .child(list)
            .child(
                h_flex()
                    .w_full()
                    .pt_2()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("probe-modal-cancel")
                            .outline()
                            .small()
                            .label(tr!("devices.flash.probe_modal_cancel"))
                            .on_click(cx.listener(|wb, _, _, cx| {
                                wb.dismiss_probe_picker_modal(cx);
                            })),
                    )
                    .child(
                        Button::new("probe-modal-confirm")
                            .primary()
                            .small()
                            .disabled(modal.choices.is_empty())
                            .label(tr!("devices.flash.probe_modal_confirm_continue"))
                            .on_click(cx.listener(|wb, _, window, cx| {
                                wb.confirm_probe_picker_modal(window, cx);
                            })),
                    ),
            );

        Some(
            div()
                .id("probe-picker-modal-backdrop")
                .absolute()
                .inset_0()
                .bg(theme.background.opacity(0.55))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|wb, _, _, cx| {
                        wb.dismiss_probe_picker_modal(cx);
                    }),
                )
                .child(card)
                .into_any_element(),
        )
    }
}

/// On Windows, an active Pinara OpenOCD/pyOCD session holds an exclusive WinUSB handle on ST-LINK /
/// CMSIS-DAP v2, causing `rusb::Device::open()` to report `Access denied` while the probe is still
/// physically attached. Reconciles that self-owned busy handle against `DeviceLockRegistry`.
fn reconcile_self_leased_probes(
    inventory: &mut ProbeInventory,
    active_leases: &[ActiveDeviceLease],
) {
    let mut changed = false;
    for kind in [ProbeKind::StLink, ProbeKind::CmsisDap] {
        let missing_leased: Vec<&str> = active_leases
            .iter()
            .filter(|l| l.probe_kind == kind)
            .filter_map(|l| l.probe_serial.as_deref())
            .filter(|sn| {
                !inventory.connected.iter().any(|c| {
                    c.selector.probe_kind == kind
                        && c.selector
                            .raw_serial_str()
                            .is_some_and(|csn| csn.eq_ignore_ascii_case(sn))
                })
            })
            .collect();
        if missing_leased.len() != 1 {
            continue;
        }
        let Some(warn_pos) = inventory.warnings.iter().position(|(wk, _)| *wk == kind) else {
            continue;
        };
        let sn = missing_leased[0];
        inventory.warnings.remove(warn_pos);

        let anonymous_indices: Vec<usize> = inventory
            .connected
            .iter()
            .enumerate()
            .filter(|(_, c)| c.selector.probe_kind == kind && c.selector.raw_serial_str().is_none())
            .map(|(i, _)| i)
            .collect();
        if anonymous_indices.len() == 1 {
            inventory.connected[anonymous_indices[0]].selector =
                ProbeSelector::with_serial(kind, sn.to_owned());
        } else if anonymous_indices.is_empty() {
            inventory.connected.push(ConnectedProbe {
                selector: ProbeSelector::with_serial(kind, sn.to_owned()),
                vendor_id: 0,
                product_id: 0,
                product_name: None,
                container_id: None,
                usb_topology_key: None,
                interfaces: Vec::new(),
                associated_com_ports: Vec::new(),
            });
        }
        changed = true;
    }
    if changed {
        inventory.probes = inventory
            .connected
            .iter()
            .map(|c| c.selector.clone())
            .collect();
    }
}
