use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, Styled as _, Task, Window, div, px, rems,
};
use pinara_core::{
    DEFAULT_PROBE_CHECK_TIMEOUT_SECS, DeviceBackendKind, DeviceBackendToolKind, ProbeKind,
    ProbeSelector, StLinkEraseScope, StLinkMaintenanceAction, TaskId, WorkspaceEpoch, tr,
};
use pinara_engine::flash::{
    ProbeCheckOutcome, ProbeCheckRequest, StLinkMaintenanceInspectRequest,
    StLinkMaintenanceOutcome, StLinkMaintenanceSession, run_openocd_probe_check_with_scripts,
};
use pinara_engine::process::CancelToken;

use super::PinaraWorkbench;
use super::probes::{BoardIdentity, PendingProbeAction};
use crate::icons::PinaraIcon;
use crate::ui::Tag;
use pinara_core::DeviceBackendPreference;
use pinara_engine::flash::{CubeProbeRequest, ProbeResolution, run_cube_probe_check};

#[derive(Default)]
pub(in crate::app) struct ProbeCheckUiState {
    pub(in crate::app) cancel: Option<CancelToken>,
    pub(in crate::app) task: Option<Task<()>>,
}

impl Drop for ProbeCheckUiState {
    fn drop(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
    }
}

pub(in crate::app) struct StLinkMaintenanceModalState {
    pub workspace_epoch: WorkspaceEpoch,
    pub probe_selector: ProbeSelector,
    pub session: Option<StLinkMaintenanceSession>,
    pub inspecting_target: bool,
    pub pending_destructive: Option<StLinkMaintenanceAction>,
    pub destructive_confirmed: bool,
    pub cancel: Option<CancelToken>,
    pub task: Option<Task<()>>,
    pub outcome: Option<StLinkMaintenanceOutcome>,
}

impl Drop for StLinkMaintenanceModalState {
    fn drop(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
    }
}

impl PinaraWorkbench {
    fn probe_check_backend(
        &self,
        probe: &ProbeSelector,
    ) -> Result<DeviceBackendKind, &'static str> {
        let chip = self.active_target_chip();
        let pref = self.effective_backend_preference();
        let cube = pref == DeviceBackendPreference::CubeProgrammerCli
            || (pref == DeviceBackendPreference::Auto
                && probe.probe_kind == ProbeKind::StLink
                && self.ready_cube_programmer_path().is_some()
                && (self.flash_profile_id().is_none()
                    || chip
                        .as_ref()
                        .is_none_or(|c| self.validate_openocd_target(c).is_err())));
        let backend = if cube {
            if probe.probe_kind != ProbeKind::StLink || probe.raw_serial_str().is_none() {
                return Err(tr!(
                    "core.flash.err_maintenance_requires_unique_stlink_serial"
                ));
            }
            self.ready_cube_programmer_path()
                .ok_or(tr!("devices.flash.err_detect_cube_programmer"))?;
            DeviceBackendKind::CubeProgrammerCli
        } else {
            self.validate_openocd_target(&chip.ok_or(tr!("devices.flash.err_select_chip"))?)?;
            DeviceBackendKind::OpenOcd
        };
        if let Some(inv) = &self.flash_panel.probes.inventory {
            inv.validate_unique_addressing(probe, backend, cube)?;
        }
        Ok(backend)
    }

    pub(super) fn probe_check_available(&self) -> Result<(), &'static str> {
        if self.workspace.is_none() || !self.cmake_project.trust_state.is_trusted() {
            return Err(tr!("devices.flash.err_trust_workspace"));
        }
        if self.flash_panel.probe_check.cancel.is_some() || self.flash_panel.is_running() {
            return Err(tr!("workbench.workflow.status_workflow_busy"));
        }
        match self.workspace_probe_resolution()? {
            ProbeResolution::NeedsUserChoice(_) => Ok(()),
            _ => self
                .probe_check_backend(&self.active_probe_selector()?)
                .map(|_| ()),
        }
    }

    /// Only the explicit action may use OpenOCD, which can halt a running MCU.
    pub(in crate::app) fn start_probe_check(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.flash_panel.probe_check.cancel.is_some() || self.flash_panel.cancel.is_some() {
            return;
        }
        if self.workspace.is_none() {
            return;
        }
        if !self.cmake_project.trust_state.is_trusted() {
            self.flash_panel.warning = Some(tr!("devices.flash.err_trust_workspace").to_owned());
            cx.notify();
            return;
        }
        let Some(probe_selector) = self.ensure_probe_or_prompt(PendingProbeAction::ProbeCheck, cx)
        else {
            return;
        };
        let backend = match self.probe_check_backend(&probe_selector) {
            Ok(backend) => backend,
            Err(err) => {
                self.flash_panel.warning = Some(err.into());
                cx.notify();
                return;
            }
        };
        self.read_probe_target(probe_selector, backend, cx);
    }

    pub(in crate::app) fn auto_detect_board(&mut self, cx: &mut Context<Self>) {
        if self.is_workflow_running() || self.active_board().is_some() {
            return;
        }
        self.try_hotplug_check(cx);
    }

    pub(in crate::app) fn try_hotplug_check(&mut self, cx: &mut Context<Self>) {
        let list = &self.flash_panel.probes;
        if !self.settings_ui.config.embedded_module_enabled
            || self.workspace.is_none()
            || !self.cmake_project.trust_state.is_trusted()
            || self.cmake_project.project_config.build.is_esp_idf()
            || !list.local_config_loaded
            || list.local_config_blocked_error.is_some()
            || self.flash_panel.probe_check.cancel.is_some()
            || self.flash_panel.is_running()
            || self.debug_panel.has_active_session()
            || self.flash_panel.maintenance_modal.is_some()
            || self.ready_cube_programmer_path().is_none()
        {
            return;
        }
        let Ok(probe) = self.active_probe_selector() else {
            return;
        };
        if probe.probe_kind != ProbeKind::StLink
            || probe.raw_serial_str().is_none()
            || !list.inventory.as_ref().is_some_and(|inv| {
                inv.validate_unique_addressing(&probe, DeviceBackendKind::CubeProgrammerCli, true)
                    .is_ok()
            })
        {
            return;
        }
        self.read_probe_target(probe, DeviceBackendKind::CubeProgrammerCli, cx);
    }

    fn read_probe_target(
        &mut self,
        probe_selector: ProbeSelector,
        backend: DeviceBackendKind,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
        let ws_id = ws.workspace_id;
        let working_dir = ws.root_path.clone();
        let chip = self.active_target_chip();
        let epoch = self.workspace_epoch;
        let task_id = TaskId(self.next_task_id);
        self.next_task_id += 1;

        let cancel = CancelToken::new();
        let locks = self.runtime.device_locks();
        let probe = probe_selector.clone();
        let job = if backend == DeviceBackendKind::CubeProgrammerCli {
            let Some(executable) = self.ready_cube_programmer_path() else {
                return;
            };
            let request = CubeProbeRequest {
                task_id,
                workspace_id: ws_id,
                workspace_epoch: epoch,
                working_dir,
                executable,
                probe,
                speed_khz: self
                    .cmake_project
                    .project_config
                    .device
                    .as_ref()
                    .and_then(|d| d.adapter_speed_khz),
            };
            let token = cancel.clone();
            self.runtime.handle().spawn(async move {
                let observed = run_cube_probe_check(request, &locks, token).await?;
                let board = BoardIdentity::from_cube(&observed);
                let message = tr!("devices.flash.cube_check_ok", board = board.label());
                Ok((board, message))
            })
        } else {
            let (Some(chip), Some(openocd)) = (&chip, self.ready_openocd_installation()) else {
                return;
            };
            let req = ProbeCheckRequest {
                task_id,
                workspace_id: ws_id,
                workspace_epoch: epoch,
                working_dir,
                openocd_executable: openocd.executable,
                extra_search_dirs: Vec::new(),
                profile: chip.to_device_profile(probe.probe_kind, backend),
                probe_selector: probe,
                timeout_secs: DEFAULT_PROBE_CHECK_TIMEOUT_SECS,
            };
            let token = cancel.clone();
            self.runtime.handle().spawn(async move {
                let outcome =
                    run_openocd_probe_check_with_scripts(req, openocd.scripts_dir, &locks, token)
                        .await;
                openocd_reading(&outcome)
            })
        };
        self.flash_panel.probes.forget_board(&probe_selector);
        let configured = self.active_target_chip();
        self.flash_panel.probe_check.cancel = Some(cancel.clone());
        self.flash_panel.warning = None;

        self.flash_panel.probe_check.task = Some(cx.spawn(async move |this, cx| {
            let res = job.await;
            let _ = this.update(cx, |this, cx| {
                if this.workspace_epoch != epoch {
                    return;
                }
                this.flash_panel.probe_check.cancel = None;
                this.flash_panel.probe_check.task = None;
                if !cancel.is_cancelled()
                    && this.cmake_project.trust_state.is_trusted()
                    && this.active_probe_selector().ok().as_ref() == Some(&probe_selector)
                    && (backend == DeviceBackendKind::CubeProgrammerCli
                        || this.active_target_chip() == configured)
                {
                    this.finish_probe_check(res.map_err(|err| err.to_string()).and_then(|r| r));
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn finish_probe_check(&mut self, result: Result<(BoardIdentity, String), String>) {
        match result {
            Ok((board, summary)) => {
                if let Ok(probe) = self.active_probe_selector() {
                    self.flash_panel.probes.record_board(probe, board);
                }
                self.notices.success(summary);
            }
            Err(message) => self.flash_panel.warning = Some(message),
        }
    }

    pub(crate) fn is_stlink_maintenance_modal_open(&self) -> bool {
        self.flash_panel.maintenance_modal.is_some()
    }

    pub(crate) fn close_stlink_maintenance_modal(&mut self, cx: &mut Context<Self>) {
        if let Some(modal) = self.flash_panel.maintenance_modal.take() {
            if let Some(cancel) = &modal.cancel {
                cancel.cancel();
            }
            cx.notify();
        }
    }

    pub(in crate::app) fn open_stlink_maintenance_modal(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.is_none() || !self.cmake_project.trust_state.is_trusted() {
            self.flash_panel.warning = Some(tr!("devices.flash.err_trust_workspace").to_owned());
            cx.notify();
            return;
        }
        if self.active_target_chip().is_none() {
            self.flash_panel.warning = Some(tr!("devices.flash.err_select_chip").to_owned());
            cx.notify();
            return;
        }
        let Some(probe) =
            self.ensure_probe_or_prompt(PendingProbeAction::OpenStLinkMaintenance, cx)
        else {
            return;
        };
        if probe.probe_kind != ProbeKind::StLink {
            self.flash_panel.warning = Some(tr!(
                "core.flash.err_cube_requires_stlink",
                probe = probe.probe_kind.label()
            ));
            cx.notify();
            return;
        }
        if probe.raw_serial_str().is_none() {
            self.flash_panel.warning =
                Some(tr!("core.flash.err_maintenance_requires_unique_stlink_serial").to_owned());
            cx.notify();
            return;
        }
        if let Some(inv) = self.flash_panel.probes.inventory.as_ref()
            && let Err(err) =
                inv.validate_unique_addressing(&probe, DeviceBackendKind::CubeProgrammerCli, true)
        {
            self.flash_panel.warning = Some(err.to_owned());
            cx.notify();
            return;
        }

        // Release any previous modal session/lease before opening a fresh one.
        self.close_stlink_maintenance_modal(cx);

        self.flash_panel.maintenance_modal = Some(StLinkMaintenanceModalState {
            workspace_epoch: self.workspace_epoch,
            probe_selector: probe,
            session: None,
            inspecting_target: false,
            pending_destructive: None,
            destructive_confirmed: false,
            cancel: None,
            task: None,
            outcome: None,
        });
        if self.ready_cube_programmer_path().is_some() {
            self.trigger_stlink_maintenance_action(StLinkMaintenanceAction::ReadDeviceInfo, cx);
        } else {
            cx.notify();
        }
    }

    pub(in crate::app) fn trigger_stlink_maintenance_action(
        &mut self,
        action: StLinkMaintenanceAction,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
        let ws_id = ws.workspace_id;
        let working_dir = ws.root_path.clone();
        let Some(chip) = self.active_target_chip() else {
            self.notices
                .error(tr!("devices.flash.err_select_chip").to_owned());
            cx.notify();
            return;
        };
        let Some(cube_exe) = self.ready_cube_programmer_path() else {
            self.notices
                .error(tr!("devices.flash.err_detect_cube_programmer").to_owned());
            cx.notify();
            return;
        };

        let probe_to_check = match self.flash_panel.maintenance_modal.as_ref() {
            Some(m) if m.cancel.is_none() && m.workspace_epoch == self.workspace_epoch => {
                m.probe_selector.clone()
            }
            _ => return,
        };
        if probe_to_check.raw_serial_str().is_none() {
            self.notices
                .error(tr!("core.flash.err_maintenance_requires_unique_stlink_serial").to_owned());
            cx.notify();
            return;
        }
        if let Some(inv) = self.flash_panel.probes.inventory.as_ref()
            && let Err(err) = inv.validate_unique_addressing(
                &probe_to_check,
                DeviceBackendKind::CubeProgrammerCli,
                true,
            )
        {
            self.notices.error(err.to_owned());
            cx.notify();
            return;
        }

        let Some(modal) = self.flash_panel.maintenance_modal.as_mut() else {
            return;
        };
        let epoch = self.workspace_epoch;
        let task_id = TaskId(self.next_task_id);

        if action == StLinkMaintenanceAction::ReadDeviceInfo {
            self.next_task_id += 1;
            self.flash_panel.probes.forget_board(&probe_to_check);
            // Drop any previous held lease before re-acquiring and re-inspecting target identity.
            modal.session = None;
            modal.inspecting_target = true;
            modal.pending_destructive = None;
            modal.destructive_confirmed = false;
            modal.outcome = None;

            let cancel = CancelToken::new();
            modal.cancel = Some(cancel.clone());
            let probe_selector = modal.probe_selector.clone();
            let locks = self.runtime.device_locks();
            let inspect_req = StLinkMaintenanceInspectRequest {
                task_id,
                workspace_id: ws_id,
                workspace_epoch: epoch,
                working_dir,
                cube_programmer_executable: cube_exe,
                chip,
                probe_selector,
                timeout_secs: 60,
            };
            let job = self.runtime.handle().spawn(async move {
                StLinkMaintenanceSession::open_and_inspect(inspect_req, &locks, cancel).await
            });
            let task = cx.spawn(async move |this, cx| {
                let res = job.await;
                let _ = this.update(cx, |this, cx| {
                    if this.workspace_epoch != epoch {
                        return;
                    }
                    if let Some(m) = this.flash_panel.maintenance_modal.as_mut() {
                        m.cancel = None;
                        m.task = None;
                        m.inspecting_target = false;
                        match res {
                            Ok(Ok(session)) => {
                                this.flash_panel.probes.record_board(
                                    m.probe_selector.clone(),
                                    BoardIdentity::from_cube(session.observed_target()),
                                );
                                this.notices
                                    .success(session.inspect_outcome().summary_message.clone());
                                m.outcome = Some(session.inspect_outcome().clone());
                                m.session = Some(session);
                            }
                            Ok(Err(failed_outcome)) => {
                                this.notices.error(failed_outcome.summary_message.clone());
                                m.outcome = Some(failed_outcome);
                                m.session = None;
                            }
                            Err(join_err) => {
                                this.notices.error(join_err.to_string());
                                m.session = None;
                            }
                        }
                        cx.notify();
                    }
                });
            });
            if let Some(m) = self.flash_panel.maintenance_modal.as_mut() {
                m.task = Some(task);
            }
            cx.notify();
            return;
        }

        // Destructive action: MUST hold a live target-verified `StLinkMaintenanceSession` lease and
        // explicit user checkbox confirmation bound to that exact observed target & erase scope!
        if !modal.destructive_confirmed || modal.pending_destructive != Some(action) {
            self.notices.error(tr!(
                "core.flash.err_maintenance_confirmation_required",
                action = action.label()
            ));
            cx.notify();
            return;
        }
        let Some(confirmation) = modal
            .session
            .as_ref()
            .and_then(|s| s.build_confirmation(action))
        else {
            self.notices
                .error(tr!("devices.flash.maint_read_target_first_hint").to_owned());
            cx.notify();
            return;
        };
        let session = modal.session.take().expect("checked session above");
        self.next_task_id += 1;

        let cancel = CancelToken::new();
        modal.cancel = Some(cancel.clone());
        modal.outcome = None;

        let job = self.runtime.handle().spawn(async move {
            session
                .execute_confirmed(task_id, action, confirmation, cancel)
                .await
        });

        let task = cx.spawn(async move |this, cx| {
            let res = job.await;
            let _ = this.update(cx, |this, cx| {
                if this.workspace_epoch != epoch {
                    return;
                }
                if let Some(m) = this.flash_panel.maintenance_modal.as_mut() {
                    m.cancel = None;
                    m.task = None;
                    m.destructive_confirmed = false;
                    m.pending_destructive = None;
                    match res {
                        Ok(outcome) => {
                            if outcome.succeeded {
                                this.notices.success(outcome.summary_message.clone());
                            } else {
                                this.notices.error(outcome.summary_message.clone());
                            }
                            m.outcome = Some(outcome);
                        }
                        Err(err) => this.notices.error(err.to_string()),
                    }
                    cx.notify();
                }
            });
        });
        if let Some(m) = self.flash_panel.maintenance_modal.as_mut() {
            m.task = Some(task);
        }
        cx.notify();
    }

    pub(crate) fn ready_cube_programmer_path(&self) -> Option<std::path::PathBuf> {
        self.tools_settings
            .report
            .as_ref()?
            .ready_device_backend_tool(DeviceBackendToolKind::Stm32CubeProgrammerCli)
            .map(|c| c.executable.clone())
    }

    pub(crate) fn ready_pyocd_path(&self) -> Option<std::path::PathBuf> {
        self.tools_settings
            .report
            .as_ref()?
            .ready_device_backend_tool(DeviceBackendToolKind::PyOcd)
            .map(|c| c.executable.clone())
    }

    /// Dedicated two-step confirmation dialog for ST-LINK maintenance (`STM32_Programmer_CLI`, F2-03).
    #[inline(never)]
    pub(crate) fn render_stlink_maintenance_modal(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let modal = self.flash_panel.maintenance_modal.as_ref()?;
        let theme = cx.theme();
        let bg = theme.popover;
        let border_color = theme.border;
        let muted_fg = theme.muted_foreground;
        let secondary_bg = theme.secondary;
        let danger_fg = theme.danger;
        let warning_fg = theme.warning;
        let success_fg = theme.success;

        let running = modal.cancel.is_some();
        let cube_path = self.ready_cube_programmer_path();
        let active_chip = self.active_target_chip();
        let chip_label = active_chip
            .as_ref()
            .map(|c| c.display_name.clone())
            .unwrap_or_else(|| tr!("devices.flash.select_chip").to_owned());
        let observed = modal.session.as_ref().map(|s| s.observed_target());
        let observed_summary = observed.map(|obs| {
            let dev_name = obs.device_name.as_deref().unwrap_or_else(|| {
                active_chip
                    .as_ref()
                    .map_or("STM32", |c| c.chip_name.as_str())
            });
            let flash_str = obs
                .flash_size_kib
                .map(|k| format!("{k} KiB"))
                .unwrap_or_else(|| tr!("core.flash.maint_flash_unknown").to_owned());
            let rdp_str = obs.rdp_level.as_deref().unwrap_or("RDP: N/A");
            tr!(
                "devices.flash.maint_observed_target_summary",
                device_name = dev_name,
                device_id = obs.device_id.as_str(),
                flash = flash_str,
                rdp = rdp_str
            )
        });

        let mut card = v_flex()
            .id("stlink-maint-modal-card")
            .w(px(560.))
            .max_w(px(620.))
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
                            .child(PinaraIcon::Wrench.sized(16.).text_color(warning_fg))
                            .child(
                                div()
                                    .text_size(rems(14.5 / 16.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(tr!("devices.flash.maint_modal_title")),
                            ),
                    )
                    .child(
                        Button::new("stlink-maint-close-icon")
                            .ghost()
                            .with_size(px(24.))
                            .icon(PinaraIcon::Close)
                            .on_click(cx.listener(|wb, _, _, cx| {
                                wb.close_stlink_maintenance_modal(cx);
                            })),
                    ),
            )
            .child(
                div()
                    .text_size(rems(12. / 16.))
                    .text_color(muted_fg)
                    .child(tr!("devices.flash.maint_modal_subtitle")),
            )
            .child(
                v_flex()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_1()
                    .rounded(px(8.))
                    .bg(secondary_bg)
                    .border_1()
                    .border_color(border_color)
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_center()
                            .child(
                                Tag::info()
                                    .xsmall()
                                    .child(modal.probe_selector.display_label()),
                            )
                            .child(div().text_size(rems(12. / 16.)).truncate().child(tr!(
                                "devices.flash.maint_configured_target_label",
                                chip = chip_label
                            ))),
                    )
                    .child(if let Some(obs_line) = observed_summary {
                        div()
                            .text_size(rems(12. / 16.))
                            .text_color(success_fg)
                            .child(obs_line)
                    } else if modal.inspecting_target {
                        div()
                            .text_size(rems(12. / 16.))
                            .text_color(muted_fg)
                            .child(tr!("devices.flash.maint_inspecting_target"))
                    } else {
                        div()
                            .text_size(rems(12. / 16.))
                            .text_color(warning_fg)
                            .child(tr!("devices.flash.maint_read_target_first_hint"))
                    }),
            );

        if cube_path.is_none() {
            card = card.child(
                div()
                    .text_size(rems(12.5 / 16.))
                    .text_color(warning_fg)
                    .child(tr!("devices.flash.err_detect_cube_programmer")),
            );
        }

        let can_read = !running && cube_path.is_some();
        let can_destructive = can_read && modal.session.is_some();
        card = card.child(
            h_flex()
                .w_full()
                .flex_wrap()
                .gap_2()
                .child(
                    Button::new("stlink-maint-read-info")
                        .primary()
                        .small()
                        .disabled(!can_read)
                        .label(tr!("devices.flash.maint_action_read_info"))
                        .on_click(cx.listener(|wb, _, _, cx| {
                            wb.trigger_stlink_maintenance_action(
                                StLinkMaintenanceAction::ReadDeviceInfo,
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new("stlink-maint-select-erase")
                        .outline()
                        .small()
                        .disabled(!can_destructive)
                        .label(tr!("devices.flash.maint_action_mass_erase"))
                        .on_click(cx.listener(|wb, _, _, cx| {
                            if let Some(m) = wb.flash_panel.maintenance_modal.as_mut()
                                && m.session.is_some()
                            {
                                m.pending_destructive = Some(StLinkMaintenanceAction::MassErase);
                                m.destructive_confirmed = false;
                                cx.notify();
                            }
                        })),
                )
                .child(
                    Button::new("stlink-maint-select-rdp0")
                        .outline()
                        .small()
                        .disabled(!can_destructive)
                        .label(tr!("devices.flash.maint_action_unlock_rdp"))
                        .on_click(cx.listener(|wb, _, _, cx| {
                            if let Some(m) = wb.flash_panel.maintenance_modal.as_mut()
                                && m.session.is_some()
                            {
                                m.pending_destructive =
                                    Some(StLinkMaintenanceAction::UnlockReadProtectionLevel0);
                                m.destructive_confirmed = false;
                                cx.notify();
                            }
                        })),
                ),
        );

        if let (Some(dest_action), Some(obs)) = (modal.pending_destructive, observed) {
            let warn_text = match dest_action {
                StLinkMaintenanceAction::MassErase => {
                    tr!("devices.flash.maint_confirm_warning_erase")
                }
                StLinkMaintenanceAction::UnlockReadProtectionLevel0 => {
                    tr!("devices.flash.maint_confirm_warning_rdp")
                }
                StLinkMaintenanceAction::ReadDeviceInfo => "",
            };
            let scope_desc = active_chip
                .as_ref()
                .and_then(|c| StLinkEraseScope::for_action(dest_action, c, obs.flash_size_kib))
                .map(|s| s.describe())
                .unwrap_or_default();
            let bound_scope_line = tr!(
                "devices.flash.maint_erase_scope_label",
                scope = scope_desc,
                serial = obs.probe_serial.as_str(),
                device_id = obs.device_id.as_str()
            );
            let checked = modal.destructive_confirmed;
            card = card.child(
                v_flex()
                    .w_full()
                    .p_3()
                    .gap_2()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(danger_fg.opacity(0.45))
                    .bg(danger_fg.opacity(0.08))
                    .child(
                        div()
                            .text_size(rems(12.5 / 16.))
                            .text_color(danger_fg)
                            .child(warn_text),
                    )
                    .child(
                        div()
                            .text_size(rems(12. / 16.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(bound_scope_line),
                    )
                    .child(
                        Checkbox::new("stlink-maint-confirm-checkbox")
                            .xsmall()
                            .checked(checked)
                            .label(tr!("devices.flash.maint_confirm_checkbox"))
                            .on_click(cx.listener(|wb, _, _, cx| {
                                if let Some(m) = wb.flash_panel.maintenance_modal.as_mut() {
                                    m.destructive_confirmed = !m.destructive_confirmed;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .justify_end()
                            .child(
                                Button::new("stlink-maint-cancel-destructive")
                                    .outline()
                                    .small()
                                    .label(tr!("devices.flash.probe_modal_cancel"))
                                    .on_click(cx.listener(|wb, _, _, cx| {
                                        if let Some(m) = wb.flash_panel.maintenance_modal.as_mut() {
                                            m.pending_destructive = None;
                                            m.destructive_confirmed = false;
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                Button::new("stlink-maint-confirm-execute")
                                    .danger()
                                    .small()
                                    .disabled(!checked || !can_destructive)
                                    .label(tr!("devices.flash.maint_confirm_execute"))
                                    .on_click(cx.listener(move |wb, _, _, cx| {
                                        wb.trigger_stlink_maintenance_action(dest_action, cx);
                                    })),
                            ),
                    ),
            );
        }

        if running {
            card = card.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_size(rems(12.5 / 16.))
                            .child(tr!("devices.flash.maint_running")),
                    )
                    .child(
                        Button::new("stlink-maint-stop")
                            .danger()
                            .xsmall()
                            .label(tr!("devices.flash.probe_modal_cancel"))
                            .on_click(cx.listener(|wb, _, _, cx| {
                                if let Some(m) = wb.flash_panel.maintenance_modal.as_ref()
                                    && let Some(c) = &m.cancel
                                {
                                    c.cancel();
                                    cx.notify();
                                }
                            })),
                    ),
            );
        }

        if let Some(outcome) = &modal.outcome {
            card = card.child(
                div()
                    .id("stlink-maint-output-scroll")
                    .max_h(px(180.))
                    .w_full()
                    .overflow_y_scrollbar()
                    .p_2()
                    .rounded(px(6.))
                    .bg(secondary_bg)
                    .font_family(theme.mono_font_family.clone())
                    .text_size(rems(11.5 / 16.))
                    .child(outcome.raw_output.clone()),
            );
        }

        card = card.child(
            h_flex().w_full().justify_end().child(
                Button::new("stlink-maint-close-btn")
                    .outline()
                    .small()
                    .label(tr!("devices.flash.maint_close"))
                    .on_click(cx.listener(|wb, _, _, cx| {
                        wb.close_stlink_maintenance_modal(cx);
                    })),
            ),
        );

        Some(
            div()
                .id("stlink-maint-modal-backdrop")
                .absolute()
                .inset_0()
                .bg(theme.background.opacity(0.55))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|wb, _, _, cx| {
                        wb.close_stlink_maintenance_modal(cx);
                    }),
                )
                .child(card)
                .into_any_element(),
        )
    }
}

pub(super) fn openocd_reading(
    outcome: &ProbeCheckOutcome,
) -> Result<(BoardIdentity, String), String> {
    if outcome.connected {
        let p = &outcome.parsed_output;
        let voltage = p
            .target_voltage_v
            .map(|v| format!("{v:.2} V"))
            .unwrap_or_else(|| "N/A".into());
        let board = BoardIdentity::from_openocd(p)
            .ok_or_else(|| tr!("engine.flash.probe_exit_zero_no_target_id").to_owned())?;
        Ok((
            board,
            tr!(
                "devices.flash.probe_check_ok",
                duration_ms = outcome.duration_ms,
                dpidr = p.swd_dpidr.as_deref().unwrap_or("N/A"),
                device_id = p.device_id.as_deref().unwrap_or("N/A"),
                flash_kib = p
                    .flash_size_kib
                    .map(|kib| kib.to_string())
                    .unwrap_or_else(|| "N/A".into()),
                voltage = voltage
            ),
        ))
    } else {
        let reason = outcome
            .failure_message
            .clone()
            .or_else(|| outcome.failure_kind.map(|k| k.label().to_owned()))
            .unwrap_or_else(|| tr!("core.flash.failure_unknown").to_owned());
        Err(tr!("devices.flash.probe_check_failed", reason = reason))
    }
}
