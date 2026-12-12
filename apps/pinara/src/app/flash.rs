mod esp_idf;
mod log;
mod maintenance;
pub(in crate::app) mod probes;

use super::serial::{SerialReleaseError, await_serial_release};
use pinara_core::{SerialDeviceConflictTarget, WorkflowAbortReason, WorkflowRunId};
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use gpui_kit::base::{Disableable as _, TestSupportExt as _};
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    scroll::ScrollableElement as _,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, Role,
    StatefulInteractiveElement as _, Styled as _, Task, Window, div, px,
};
use pinara_core::{
    BuildArtifact, DeviceBackendKind, DeviceBackendPreference, DeviceBackendRouter,
    DeviceBackendToolKind, DeviceOperationKind, FlashOptions, FlashRecord, FlashStage, FlashStatus,
    ProbeKind, ProbeSelector, SupportTier, TargetChipSpec, TaskId,
    backend_supports_external_memory, builtin_target_chips, format_memory_bytes,
    resolve_target_chip_with_assets, tr, validate_artifact_for_write_backend,
    validate_load_segments_for_backend,
};
use pinara_engine::flash::{
    FlashEvent, FlashLogBatch, ProbeResolution, RoutedFlashRequest, run_routed_flash_pipeline,
};
use pinara_engine::process::CancelToken;
use tokio::sync::mpsc;

use super::PinaraWorkbench;
use crate::icons::PinaraIcon;
use crate::panels::log_highlight::LogPalette;
use crate::ui::{self, BannerTone};

#[cfg(test)]
pub(super) mod tests;

#[derive(Default)]
pub(super) struct FlashPanel {
    pub(super) workflow_run_id: Option<WorkflowRunId>,
    pub(super) probes: probes::ProbeList,
    pub(super) probe_check: maintenance::ProbeCheckUiState,
    pub(super) maintenance_modal: Option<maintenance::StLinkMaintenanceModalState>,
    cancel: Option<CancelToken>,
    stage: Option<FlashStage>,
    live_log: String,
    latest: Option<FlashRecord>,
    pub(super) warning: Option<String>,
    task: Option<Task<()>>,
    esp_result: Option<String>,
}

impl FlashPanel {
    fn append_log(&mut self, batch: FlashLogBatch) {
        if batch.dropped_chunks > 0 {
            self.live_log
                .push_str(tr!("devices.flash.live_log_omitted"));
        }
        for chunk in batch.chunks {
            self.live_log.push_str(&chunk.text_lossy);
        }
        self.trim_log();
    }

    fn trim_log(&mut self) {
        const MAX_BYTES: usize = 32 * 1024;
        if self.live_log.len() > MAX_BYTES {
            let start = self
                .live_log
                .ceil_char_boundary(self.live_log.len() - MAX_BYTES);
            self.live_log.drain(..start);
        }
    }

    pub(in crate::app) fn is_running(&self) -> bool {
        self.cancel.is_some()
    }

    pub(super) fn cancel(&self) {
        if let Some(token) = &self.cancel {
            token.cancel();
        }
        if let Some(token) = &self.probe_check.cancel {
            token.cancel();
        }
        if let Some(modal) = &self.maintenance_modal
            && let Some(token) = &modal.cancel
        {
            token.cancel();
        }
    }
}

impl Drop for FlashPanel {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl PinaraWorkbench {
    pub(super) fn load_latest_flash_record(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let epoch = self.workspace_epoch;
        let store = self.flash_store.clone();
        let read = self
            .runtime
            .handle()
            .spawn_blocking(move || store.latest_for_workspace_sync(&root));
        cx.spawn(async move |this, cx| {
            let result = read
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r.map_err(|e| e.to_string()));
            let _ = this.update(cx, |this, cx| {
                if this.workspace_epoch == epoch
                    && this.flash_panel.task.is_none()
                    && this.flash_panel.latest.is_none()
                {
                    match result {
                        Ok(record) => this.flash_panel.latest = record,
                        Err(err) => {
                            this.flash_panel.warning =
                                Some(tr!("devices.flash.load_latest_failed", err = err))
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn flash_profile_id(&self) -> Option<&str> {
        self.cmake_project
            .project_config
            .device
            .as_ref()
            .and_then(|d| d.effective_chip_or_profile())
            .or_else(|| {
                let ioc = pinara_core::FilePathKey::from_path(self.active_ioc_relative_path()?);
                self.cubemx_state
                    .inferred_ioc_chips
                    .iter()
                    .find_map(|(path, chip)| {
                        (pinara_core::FilePathKey::from_path(path) == ioc).then_some(chip.as_str())
                    })
            })
    }

    pub(crate) fn active_target_chip(&self) -> Option<TargetChipSpec> {
        let id_or_part = self.flash_profile_id()?;
        let (pack_path, external_loader) = match &self.cmake_project.project_config.device {
            Some(dev_cfg) => (
                dev_cfg
                    .pack
                    .as_deref()
                    .map(|pack| self.resolve_device_asset_path(pack)),
                dev_cfg
                    .external_loader
                    .as_deref()
                    .map(|loader| self.resolve_external_loader_path(loader)),
            ),
            None => (None, None),
        };
        resolve_target_chip_with_assets(id_or_part, pack_path, external_loader)
    }

    fn resolve_device_asset_path(&self, raw: &std::path::Path) -> PathBuf {
        if raw.is_absolute() {
            raw.to_path_buf()
        } else if let Some(root) = self.workspace_root_path() {
            root.join(raw)
        } else {
            raw.to_path_buf()
        }
    }

    fn resolve_external_loader_path(&self, raw: &std::path::Path) -> PathBuf {
        if raw.is_absolute() {
            return raw.to_path_buf();
        }
        // Pure lexical resolution on the UI thread (no blocking filesystem stat).
        // If `raw` is a bare loader filename without path separators and CubeProgrammer reported
        // an ExternalLoader directory while no workspace is open, anchor there; otherwise engine
        // execution checks workspace-relative and CubeProgrammer ExternalLoader paths asynchronously.
        if self.workspace_root_path().is_none()
            && raw.components().count() == 1
            && let Some(aux_dir) = self
                .tools_settings
                .report
                .as_ref()
                .and_then(|r| {
                    r.ready_device_backend_tool(DeviceBackendToolKind::Stm32CubeProgrammerCli)
                })
                .and_then(|c| c.auxiliary_dir.as_ref())
        {
            return aux_dir.join(raw);
        }
        self.resolve_device_asset_path(raw)
    }

    pub(crate) fn effective_backend_preference(&self) -> DeviceBackendPreference {
        self.flash_panel
            .probes
            .local_config
            .backend_override
            .or_else(|| {
                self.cmake_project
                    .project_config
                    .device
                    .as_ref()
                    .and_then(|d| d.backend)
            })
            .unwrap_or(DeviceBackendPreference::Auto)
    }

    pub(super) fn missing_openocd_error(&self) -> &'static str {
        if self
            .tools_settings
            .report
            .as_ref()
            .is_some_and(|r| r.has_openocd_without_scripts())
        {
            tr!("devices.flash.err_openocd_missing_scripts")
        } else {
            tr!("devices.flash.err_detect_openocd")
        }
    }

    pub(super) fn probe_hint_for_routing(
        &self,
        backend_pref: DeviceBackendPreference,
    ) -> ProbeSelector {
        if let Ok(sel) = self.active_probe_selector() {
            return sel;
        }
        if let Ok(ProbeResolution::NeedsUserChoice(choices)) = self.workspace_probe_resolution() {
            let idx = pinara_engine::flash::ProbeInventory::preselected_choice_index(
                &choices,
                &self.settings_ui.config.probe_serials,
            );
            if let Some(choice) = choices.get(idx).or_else(|| choices.first()) {
                return choice.selector.clone();
            }
        }
        let default_kind = self
            .cmake_project
            .project_config
            .device
            .as_ref()
            .and_then(|d| d.legacy_pinned_probe_kind())
            .unwrap_or(match backend_pref {
                DeviceBackendPreference::PyOcdPack => ProbeKind::CmsisDap,
                _ => ProbeKind::StLink,
            });
        ProbeSelector::any(default_kind)
    }

    pub(super) fn validate_write_image_preflight(
        chip: &TargetChipSpec,
        backend: DeviceBackendKind,
        artifact: &BuildArtifact,
    ) -> Result<(), &'static str> {
        if validate_artifact_for_write_backend(chip, backend, artifact).is_ok() {
            return Ok(());
        }
        let seg_check = validate_load_segments_for_backend(chip, backend, &artifact.load_segments);
        if seg_check.external_memory_segments > 0
            && !backend_supports_external_memory(chip, backend)
        {
            return Err(tr!("devices.debug.err_launch_external_segment_unsupported"));
        }
        let img = artifact.program_image_ref();
        if img.format == pinara_core::ProgramImageFormat::RawBin
            && img
                .base_address
                .is_some_and(|a| (0x6000_0000..0xA000_0000).contains(&a))
            && !backend_supports_external_memory(chip, backend)
        {
            return Err(tr!("devices.debug.err_launch_external_segment_unsupported"));
        }
        Err(tr!("devices.flash.err_segment_overflow_preflight"))
    }

    pub(crate) fn select_project_target_chip(&mut self, chip_id: String, cx: &mut Context<Self>) {
        if self.flash_panel.cancel.is_some()
            || self.is_workflow_running()
            || self.debug_panel.has_active_session()
        {
            return;
        }
        let dev = self
            .cmake_project
            .project_config
            .device
            .get_or_insert_with(Default::default);
        dev.chip = Some(chip_id);
        dev.profile = None;
        self.invalidate_device_inspection();
        self.cmake_project.recompute_dirty();
        cx.notify();
    }

    pub(super) fn non_executable_target_error(&self) -> &'static str {
        if self.active_build_provider() == Some(pinara_core::BuildProviderKind::KeilUvprojx) {
            tr!("devices.flash.err_static_library_target")
        } else {
            tr!("devices.flash.err_non_executable_target")
        }
    }

    pub(in crate::app) fn flash_device_preflight(
        &self,
    ) -> Result<(TargetChipSpec, DeviceBackendPreference), &'static str> {
        let project = &self.cmake_project;
        if self.workspace.is_none() {
            return Err(tr!("devices.flash.err_open_cmake_project"));
        }
        if !project.trust_state.is_trusted() {
            return Err(tr!("devices.flash.err_trust_workspace"));
        }
        if self.is_building() || project.configuring || project.inspecting {
            return Err(tr!("devices.flash.err_wait_configure_or_build"));
        }
        if project.project_config.build.is_esp_idf() {
            return Err(tr!("devices.flash.esp_debug"));
        }
        if project.ambiguous_entries {
            return Err(tr!("devices.flash.err_select_build_entry"));
        }
        if !self.active_target_is_executable() {
            return Err(self.non_executable_target_error());
        }
        let chip = self
            .active_target_chip()
            .ok_or(tr!("devices.flash.err_select_profile"))?;
        Ok((chip, self.effective_backend_preference()))
    }

    pub(super) fn admitted_device_artifact(
        &self,
    ) -> Result<(&BuildArtifact, TargetChipSpec, DeviceBackendPreference), &'static str> {
        let (chip, pref) = self.flash_device_preflight()?;
        let artifact = self
            .active_artifact_for_current_target()
            .ok_or(tr!("devices.flash.err_build_current_target"))?;
        if artifact.source_state.modified_during_build {
            return Err(tr!("devices.flash.err_source_modified_during_build"));
        }
        Ok((artifact, chip, pref))
    }

    pub(super) fn flash_inputs(
        &self,
    ) -> Result<(&BuildArtifact, TargetChipSpec, DeviceBackendPreference), &'static str> {
        let (artifact, chip, pref) = self.admitted_device_artifact()?;
        self.validate_flash_route(artifact, &chip, pref)?;
        Ok((artifact, chip, pref))
    }

    fn validate_flash_route(
        &self,
        artifact: &BuildArtifact,
        chip: &TargetChipSpec,
        backend_pref: DeviceBackendPreference,
    ) -> Result<(), &'static str> {
        let probe_hint = self.probe_hint_for_routing(backend_pref);
        let route =
            DeviceBackendRouter::route(chip, &probe_hint, DeviceOperationKind::Flash, backend_pref)
                .map_err(|_| {
                    if backend_pref == DeviceBackendPreference::Auto
                        && chip.external_loader.is_some()
                        && probe_hint.probe_kind != ProbeKind::StLink
                    {
                        tr!("core.flash.err_external_loader_requires_stlink")
                    } else {
                        tr!("core.flash.err_probe_kind_mismatch")
                    }
                })?;

        match route.backend {
            DeviceBackendKind::OpenOcd => {
                if self.ready_openocd_installation().is_none() {
                    return Err(self.missing_openocd_error());
                }
            }
            DeviceBackendKind::CubeProgrammerCli => {
                if self.ready_cube_programmer_path().is_none() {
                    return Err(tr!("devices.flash.err_detect_cube_programmer"));
                }
            }
            DeviceBackendKind::PyOcdPack => {
                if self.ready_pyocd_path().is_none() {
                    return Err(tr!("devices.flash.err_detect_pyocd"));
                }
            }
        }

        Self::validate_write_image_preflight(chip, route.backend, artifact)?;
        if let (Ok(active_sel), Some(inv)) = (
            self.active_probe_selector(),
            self.flash_panel.probes.inventory.as_ref(),
        ) {
            inv.validate_unique_addressing(&active_sel, route.backend, false)?;
        }

        Ok(())
    }

    pub(in crate::app) fn start_flash(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.flash_panel.cancel.is_some() || self.is_workflow_running() {
            return;
        }
        let Ok((artifact, _, _)) = self.admitted_device_artifact() else {
            return;
        };
        let artifact = artifact.clone();
        if self
            .ensure_probe_or_prompt(probes::PendingProbeAction::Flash, cx)
            .is_none()
        {
            return;
        }
        if let Err(err) =
            self.start_flash_with_verified_artifact(artifact, None, None, None, None, cx)
        {
            self.flash_panel.warning = Some(err);
            cx.notify();
        }
    }

    pub(in crate::app) fn start_flash_with_verified_artifact(
        &mut self,
        artifact: BuildArtifact,
        run_after_flash_override: Option<bool>,
        workflow_run_id: Option<WorkflowRunId>,
        expected_input_version: Option<u64>,
        workflow_cancel: Option<CancelToken>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.flash_panel.cancel.is_some() {
            return Err(tr!("workbench.workflow.status_workflow_busy").to_string());
        }
        let (chip, backend_preference) = self.flash_device_preflight().map_err(str::to_string)?;
        if artifact.source_state.modified_during_build {
            return Err(tr!("devices.flash.err_source_modified_during_build").to_string());
        }
        let options = self
            .cmake_project
            .project_config
            .flash
            .clone()
            .unwrap_or_default();
        let probe_selector = self.active_probe_selector().map_err(str::to_owned)?;
        self.validate_flash_route(&artifact, &chip, backend_preference)
            .map_err(str::to_owned)?;
        let single_probe = self.is_single_probe_of_kind(probe_selector.probe_kind);
        let epoch = self.workspace_epoch;
        let task_id = TaskId(self.next_task_id);
        self.next_task_id += 1;
        let conflict_target = SerialDeviceConflictTarget::CompositeProbe {
            probe: probe_selector.clone(),
            single_probe_of_kind: single_probe,
        };
        let suspended = self.suspend_serial_if_conflicting(&conflict_target, task_id, cx);
        let (suspended_lease, serial_wait) = match suspended {
            Some((lease, waiting)) => (Some(lease), waiting),
            None => (None, Vec::new()),
        };

        let artifact_id_for_wf = artifact.artifact_id.clone();
        let openocd = self.ready_openocd_installation();
        let request = RoutedFlashRequest {
            task_id,
            workspace_id: self
                .workspace
                .as_ref()
                .expect("flash requires a workspace")
                .workspace_id,
            workspace_epoch: epoch,
            workspace_root: artifact.workspace_root.clone(),
            artifact,
            chip,
            probe_selector,
            backend_preference,
            openocd_executable: openocd.as_ref().map(|o| o.executable.clone()),
            openocd_scripts_dir: openocd.and_then(|o| o.scripts_dir),
            cube_programmer_executable: self.ready_cube_programmer_path(),
            pyocd_executable: self.ready_pyocd_path(),
            extra_search_dirs: Vec::new(),
            options: FlashOptions {
                verify: options.verify,
                reset_and_run: run_after_flash_override.unwrap_or(options.run_after_flash),
                ..Default::default()
            },
        };
        let cancel = workflow_cancel.unwrap_or_default();
        self.success_notice = None;
        self.flash_panel.cancel = Some(cancel.clone());
        self.flash_panel.workflow_run_id = workflow_run_id;
        self.flash_panel.stage = Some(FlashStage::VerifyingArtifact);
        self.flash_panel.live_log.clear();
        self.flash_panel.warning = None;
        let locks = self.runtime.device_locks();
        let artifacts = self.artifact_store.clone();
        let records = self.flash_store.clone();
        let serial_release_timeout = self.serial_release_timeout;
        let input_version_counter = self.workspace_input_version.clone();
        let (events, mut event_rx) = mpsc::channel(16);
        let (logs, mut log_rx) = mpsc::channel(64);
        let job = self.runtime.handle().spawn(async move {
            if !serial_wait.is_empty() {
                match await_serial_release(serial_wait, &cancel, serial_release_timeout).await {
                    Ok(()) => {}
                    Err(SerialReleaseError::Cancelled) => {
                        return Err(WorkflowAbortReason::CancelledByUser);
                    }
                    Err(SerialReleaseError::TimedOut) => {
                        return Err(WorkflowAbortReason::FlashFailed {
                            detail: tr!("workbench.workflow.err_serial_release_timeout")
                                .to_string(),
                        });
                    }
                }
            }
            if cancel.is_cancelled() {
                return Err(WorkflowAbortReason::CancelledByUser);
            }
            if let Some(expected_ver) = expected_input_version
                && input_version_counter.load(Ordering::SeqCst) != expected_ver
            {
                return Err(WorkflowAbortReason::SourceModifiedDuringBuild);
            }
            Ok(run_routed_flash_pipeline(
                request,
                &locks,
                Some(&artifacts),
                Some(&records),
                cancel,
                Some(events),
                Some(logs),
            )
            .await)
        });
        self.flash_panel.task = Some(cx.spawn(async move |this, cx| {
            loop {
                let updated = tokio::select! {
                    event = event_rx.recv() => {
                        let Some(FlashEvent::StageChanged(stage)) = event else { break; };
                        this.update(cx, |this, cx| {
                            if this.workspace_epoch == epoch {
                                this.flash_panel.stage = Some(stage);
                                cx.notify();
                            }
                        })
                    }
                    Some(batch) = log_rx.recv() => this.update(cx, |this, cx| {
                        if this.workspace_epoch == epoch {
                            this.flash_panel.append_log(batch);
                            cx.notify();
                        }
                    }),
                };
                if updated.is_err() {
                    return;
                }
            }
            let outcome = job.await;
            let _ = this.update(cx, |this, cx| {
                if this.workspace_epoch != epoch {
                    return;
                }
                let panel = &mut this.flash_panel;
                panel.task = None;
                panel.cancel = None;
                panel.workflow_run_id = None;
                panel.stage = None;
                let wf_result: Result<(), WorkflowAbortReason> = match outcome {
                    Ok(Ok(outcome)) => {
                        let status_res = match outcome.record.status {
                            FlashStatus::Succeeded => Ok(()),
                            FlashStatus::Failed => Err(WorkflowAbortReason::FlashFailed {
                                detail: outcome.record.failure_message.clone().unwrap_or_else(
                                    || tr!("devices.flash.status_failed").to_string(),
                                ),
                            }),
                            FlashStatus::Cancelled => Err(WorkflowAbortReason::CancelledByUser),
                            FlashStatus::TimedOut => Err(WorkflowAbortReason::FlashFailed {
                                detail: tr!("devices.flash.status_timed_out").to_string(),
                            }),
                        };
                        let success = outcome.record.is_verified_success().then(|| {
                            format!(
                                "{} · {} ({}) · {} ms",
                                tr!("devices.flash.status_verified_success"),
                                outcome.record.profile_display_name,
                                outcome.record.backend_kind.label(),
                                outcome.record.duration_ms
                            )
                        });
                        panel.latest = Some(outcome.record);
                        panel.warning = match (&status_res, outcome.record_persist_warning) {
                            (Err(WorkflowAbortReason::FlashFailed { detail }), Some(warning)) => {
                                Some(format!("{detail}\n{warning}"))
                            }
                            (Err(WorkflowAbortReason::FlashFailed { detail }), None) => {
                                Some(detail.clone())
                            }
                            (_, warning) => warning,
                        };
                        if let Some(message) = success {
                            this.show_success_notice(message, cx);
                        }
                        status_res
                    }
                    Ok(Err(early_abort)) => {
                        if !matches!(early_abort, WorkflowAbortReason::CancelledByUser) {
                            panel.warning = Some(early_abort.message());
                        }
                        Err(early_abort)
                    }
                    Err(err) => {
                        let msg = tr!("devices.flash.task_exited_abnormally", err = err);
                        panel.warning = Some(msg.clone());
                        Err(WorkflowAbortReason::FlashFailed { detail: msg })
                    }
                };
                if let Some(lease) = &suspended_lease {
                    this.resume_suspended_serial(lease, cx);
                }
                if let Some(run_id) = workflow_run_id {
                    this.on_workflow_flash_finished(run_id, artifact_id_for_wf, wf_result, cx);
                }
                this.drain_deferred_cubemx_regeneration_headless(cx);
                cx.notify();
            });
        }));
        cx.notify();
        Ok(())
    }

    #[inline(never)]
    pub(super) fn render_flash_warning(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let panel = &self.flash_panel;
        let message = panel.warning.as_ref().or(panel.probes.error.as_ref())?;
        let dismiss = Button::new("dismiss-flash-warning")
            .ghost()
            .xsmall()
            .label(tr!("workbench.window.btn_ignore"))
            .on_click(cx.listener(|this, _, _, cx| {
                if this.flash_panel.warning.take().is_none() {
                    this.flash_panel.probes.error = None;
                }
                cx.notify();
            }));
        Some(
            div()
                .id("flash-warning")
                .test_support()
                .role(Role::Status)
                .aria_label(message.clone())
                .child(ui::banner(
                    BannerTone::Warning,
                    PinaraIcon::Warning,
                    message.clone(),
                    dismiss,
                    cx,
                ))
                .into_any_element(),
        )
    }

    #[inline(never)]
    pub(crate) fn render_flash_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.cmake_project.project_config.build.is_esp_idf() {
            return self.render_esp_flash_panel(cx);
        }
        let panel = &self.flash_panel;
        let running = panel.cancel.is_some();
        let cancelling = panel.cancel.as_ref().is_some_and(CancelToken::is_cancelled);
        let probe_checking = panel.probe_check.cancel.is_some();

        let active_chip = self.active_target_chip();
        let active_probe_kind = self
            .active_probe_selector()
            .map(|p| p.probe_kind)
            .unwrap_or(ProbeKind::StLink);
        let backend_pref = self.effective_backend_preference();
        let routed = active_chip.as_ref().and_then(|chip| {
            let probe = self
                .active_probe_selector()
                .unwrap_or_else(|_| ProbeSelector::any(active_probe_kind));
            DeviceBackendRouter::route(chip, &probe, DeviceOperationKind::Flash, backend_pref).ok()
        });

        let selected_chip_id = active_chip.as_ref().map(|c| c.chip_id.clone());
        let chip_label = active_chip
            .as_ref()
            .map(|c| c.display_name.clone())
            .or_else(|| self.flash_profile_id().map(str::to_owned))
            .unwrap_or_else(|| tr!("devices.flash.select_chip").into());

        let view = cx.entity();
        let epoch = self.workspace_epoch;
        let picker = Button::new("flash-profile")
            .outline()
            .small()
            .compact()
            .dropdown_caret(true)
            .disabled(
                running
                    || self.is_workflow_running()
                    || self.debug_panel.has_active_session()
                    || self.cmake_project.inspecting
                    || self.workspace.is_none(),
            )
            .label(chip_label)
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                let backend_for_badge = match backend_pref {
                    DeviceBackendPreference::Auto | DeviceBackendPreference::OpenOcd => {
                        DeviceBackendKind::OpenOcd
                    }
                    DeviceBackendPreference::CubeProgrammerCli => {
                        DeviceBackendKind::CubeProgrammerCli
                    }
                    DeviceBackendPreference::PyOcdPack => DeviceBackendKind::PyOcdPack,
                };
                for chip in builtin_target_chips() {
                    let view = view.clone();
                    let tier = chip.support_tier_for(active_probe_kind, backend_for_badge);
                    let cid = chip.chip_id.clone();
                    menu = menu.item(
                        PopupMenuItem::new(format!("{} · {}", chip.display_name, tier.label()))
                            .checked(selected_chip_id.as_deref() == Some(cid.as_str()))
                            .on_click(move |_, _, cx| {
                                let chosen = cid.clone();
                                view.update(cx, |wb, cx| {
                                    if wb.workspace_epoch == epoch {
                                        wb.select_project_target_chip(chosen, cx);
                                    }
                                })
                            }),
                    );
                }
                menu
            });

        let view_backend = cx.entity();
        let backend_picker = Button::new("flash-backend-pref")
            .outline()
            .small()
            .compact()
            .dropdown_caret(true)
            .disabled(
                running
                    || self.is_workflow_running()
                    || !self.flash_panel.probes.local_config_loaded
                    || self.workspace.is_none(),
            )
            .label(backend_pref.label())
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                for &pref in DeviceBackendPreference::ALL {
                    let view = view_backend.clone();
                    menu = menu.item(
                        PopupMenuItem::new(pref.label())
                            .checked(pref == backend_pref)
                            .on_click(move |_, _, cx| {
                                view.update(cx, |wb, cx| {
                                    if wb.workspace_epoch == epoch {
                                        wb.set_local_backend_preference(pref, cx);
                                    }
                                })
                            }),
                    );
                }
                menu
            });

        let probe_res = self.workspace_probe_resolution();
        let can_prompt_multi_probe = matches!(probe_res, Ok(ProbeResolution::NeedsUserChoice(_)));
        let inputs = self.flash_inputs().and_then(|inputs| {
            if !can_prompt_multi_probe {
                let probe = self.active_probe_selector()?;
                DeviceBackendRouter::route(&inputs.1, &probe, DeviceOperationKind::Flash, inputs.2)
                    .map_err(|_| tr!("core.flash.err_probe_kind_mismatch"))?;
            }
            Ok(inputs)
        });

        let options = self
            .cmake_project
            .project_config
            .flash
            .clone()
            .unwrap_or_default();
        let action = if options.verify {
            tr!("devices.flash.action_flash_and_verify")
        } else {
            tr!("devices.flash.action_flash")
        };

        let mut row = h_flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(picker)
            .child(self.render_probe_picker(cx))
            .child(backend_picker);

        if running {
            row = row.child(
                Button::new("flash-stop")
                    .danger()
                    .small()
                    .label(if cancelling {
                        tr!("devices.flash.action_cancelling")
                    } else {
                        tr!("devices.flash.action_cancel_flash")
                    })
                    .disabled(cancelling)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.flash_panel.cancel();
                        cx.notify();
                    })),
            );
        } else {
            row = row.child(
                Button::new("flash-start-button")
                    .primary()
                    .small()
                    .label(action)
                    .disabled(inputs.is_err())
                    .on_click(cx.listener(|this, _, window, cx| this.start_flash(window, cx))),
            );
        }

        // Explicit Target MCU check button (isolated from USB probe refresh)
        let can_probe_check = !running
            && !probe_checking
            && self.workspace.is_some()
            && self.cmake_project.trust_state.is_trusted()
            && active_chip.is_some()
            && self.ready_openocd_installation().is_some()
            && (self.active_probe_selector().is_ok() || can_prompt_multi_probe);
        row = row.child(
            Button::new("flash-probe-check")
                .outline()
                .small()
                .disabled(!can_probe_check)
                .label(if probe_checking {
                    tr!("devices.flash.action_probe_checking")
                } else {
                    tr!("devices.flash.action_probe_check")
                })
                .on_click(cx.listener(|this, _, window, cx| this.start_probe_check(window, cx))),
        );

        // ST-LINK isolated maintenance button (`STM32_Programmer_CLI`, F2-03)
        let stlink_eligible = self
            .active_probe_selector()
            .map(|p| p.probe_kind == ProbeKind::StLink)
            .unwrap_or(can_prompt_multi_probe);
        if stlink_eligible {
            row = row.child(
                Button::new("flash-stlink-maintenance")
                    .outline()
                    .small()
                    .disabled(
                        running
                            || self.workspace.is_none()
                            || !self.cmake_project.trust_state.is_trusted(),
                    )
                    .label(tr!("devices.flash.action_stlink_maintenance"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_stlink_maintenance_modal(window, cx)
                    })),
            );
        }

        let palette = LogPalette::from_theme(cx.theme());
        let mut body = v_flex()
            .id("flash-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .p_2()
            .gap_1()
            .text_sm()
            .child(row);

        if !running {
            let mut details = Vec::new();
            let mut summary = Vec::new();
            if let Some(route) = &routed {
                if route.support_tier == SupportTier::Verified {
                    details.push(route.support_tier.label().to_owned());
                } else {
                    summary.push(route.support_tier.label().to_owned());
                }
                details.push(tr!(
                    "devices.flash.routed_backend_badge",
                    backend = route.backend.label()
                ));
                if route.backend == DeviceBackendKind::OpenOcd {
                    let scripts = if self
                        .ready_openocd_installation()
                        .is_some_and(|o| o.scripts_dir.is_some())
                    {
                        tr!("devices.flash.scripts_bound_badge")
                    } else {
                        tr!("devices.flash.scripts_default_badge")
                    };
                    details.push(scripts.to_owned());
                }
            }
            match inputs {
                Ok((art, _, _)) => {
                    let img = art.program_image_ref();
                    if img.is_separate_from_symbols {
                        let image = img.path.file_name().unwrap_or_default().to_string_lossy();
                        let symbols = art
                            .symbol_elf_path()
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy();
                        summary.push(tr!(
                            "devices.flash.separate_image_badge",
                            image = image,
                            symbols = symbols
                        ));
                    } else {
                        summary.push(art.target_name.as_deref().unwrap_or("ELF").to_owned());
                    }
                    summary.push(art.configure_preset.clone());
                    let mut identity = art.artifact_id.to_string();
                    if let Some(img) = &art.program_image {
                        identity.push_str(&tr!(
                            "devices.flash.bound_image_suffix",
                            format = img.format.short_label(),
                            size = format_memory_bytes(img.image_byte_len)
                        ));
                    }
                    if options.run_after_flash {
                        identity.push_str(tr!("devices.flash.reset_after_flash_suffix"));
                    }
                    summary.push(identity);
                    let count = art.loadable_segments().len();
                    if count > 1 {
                        details.push(tr!(
                            "devices.flash.multi_segment_summary",
                            count = count,
                            bytes = art.total_loadable_bytes()
                        ));
                    }
                }
                Err(reason) => summary.push(reason.to_owned()),
            }
            let summary = summary.join(" · ");
            details.insert(0, summary.clone());
            let tooltip = details.join("\n");
            body = body.child(
                div()
                    .id("flash-summary")
                    .text_xs()
                    .text_color(palette.muted)
                    .truncate()
                    .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                    .child(summary),
            );
        }

        if let Some(message) = &panel.probe_check.last_success {
            body = body.child(div().text_color(cx.theme().success).child(message.clone()));
        }
        let summary = if running {
            body = body.child(log::render_log(&panel.live_log, false, cx));
            panel
                .stage
                .map(|stage| (stage.label().to_owned(), palette.blue))
        } else if let Some(record) = &panel.latest {
            let status = match record.status {
                FlashStatus::Succeeded if record.is_verified_success() => None,
                FlashStatus::Succeeded => Some((
                    tr!("devices.flash.status_written_unverified"),
                    palette.warning,
                )),
                FlashStatus::Failed => Some((tr!("devices.flash.status_failed"), palette.danger)),
                FlashStatus::Cancelled => {
                    Some((tr!("devices.flash.status_cancelled"), palette.muted))
                }
                FlashStatus::TimedOut => {
                    Some((tr!("devices.flash.status_timed_out"), palette.danger))
                }
            };
            let metadata = v_flex()
                .text_color(palette.muted)
                .text_size(px(11.5))
                .line_height(px(16.))
                .child(tr!(
                    "devices.flash.latest_record_artifact",
                    artifact_id = record.artifact_id.as_str(),
                    sha256 = record.elf_sha256.as_str()
                ))
                .when_some(
                    record
                        .program_image_format
                        .zip(record.program_image_sha256.as_deref()),
                    |body, (fmt, img_sha)| {
                        body.child(tr!(
                            "devices.flash.latest_record_bound_image",
                            format = fmt.short_label(),
                            sha256 = img_sha
                        ))
                    },
                );
            body = body.child(metadata).child(log::render_log(
                &record.backend_log_tail.join("\n"),
                record.backend_log_truncated,
                cx,
            ));
            status.map(|(status, color)| {
                let summary = tr!(
                    "devices.flash.latest_record_summary",
                    status = status,
                    profile = format!(
                        "{} ({})",
                        record.profile_display_name,
                        record.backend_kind.label()
                    ),
                    duration_ms = record.duration_ms
                );
                (summary, color)
            })
        } else {
            None
        };
        v_flex()
            .flex_1()
            .min_h_0()
            .child(body)
            .when_some(summary, |container, (text, color)| {
                container.child(
                    div()
                        .id("flash-status")
                        .test_support()
                        .when_some(
                            panel
                                .latest
                                .as_ref()
                                .filter(|_| !running)
                                .and_then(|record| record.failure_message.clone()),
                            |bar, reason| {
                                bar.tooltip(move |window, cx| {
                                    Tooltip::new(reason.clone()).build(window, cx)
                                })
                            },
                        )
                        .role(Role::Status)
                        .aria_label(text.clone())
                        .flex_shrink_0()
                        .border_t_1()
                        .border_color(palette.separator)
                        .bg(palette.badge_bg(color))
                        .px_2()
                        .py_1()
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .text_color(color)
                        .child(text),
                )
            })
            .into_any_element()
    }
}
