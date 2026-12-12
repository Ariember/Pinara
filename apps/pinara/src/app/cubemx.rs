//! STM32CubeMX `.ioc` discovery, one-click GUI launch, debounced regeneration handling,
//! clean-tab smooth reload / dirty-tab conflict protection, and provider-aware build-fact +
//! `clangd` refresh (`B2-05` / Development Plan v0.2 §3.3.2).

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, PathPromptOptions, Styled as _, Subscription, Window, div, px,
    rems,
};
use pinara_core::{
    BuildProviderKind, CubeMxRefreshPlan, CubeMxRegenerationBatch, DerivedCompileCommandsSnapshot,
    DiskFingerprint, ExternalChangeKind, FilePathKey, HostToolKind, OutputStream, PinaraError,
    ProcessExitStatus, TaskId, ToolKind, ToolchainConsistencyStatus, WorkflowProviderKind,
    WorkflowTargetKey, WorkspaceEpoch, plan_cubemx_provider_refresh, strip_windows_verbatim_prefix,
    tr,
};
use pinara_engine::{
    cmake::{
        CmakeConfigureRequest, configure_preset_and_read_file_api_locked,
        inspect_cmake_workspace_with_context,
    },
    cubemx::{
        CubeMxDiscoveryOptions, CubeMxProbeResult, discover_cubemx, launch_cubemx_ioc,
        scan_workspace_ioc_files,
    },
    document_io::read_disk_metadata,
    lsp::{generate_keil_derived_clangd_db, generate_makefile_derived_clangd_db},
    persistence::diff_buffer_against_disk,
    process::CancelToken,
    project_inspect::{WorkspaceProjectInspection, inspect_workspace_project_readonly},
};

use super::PinaraWorkbench;
use crate::icons::PinaraIcon;
use crate::panels::settings::SettingsPage;
use crate::ui::{self, Tag};
use crate::workbench::DocumentBanner;

/// Extension seam for non-CMake build providers (`Keil .uvprojx`, `CubeMX Makefile` in `L2-01` / `B2-02..04`)
/// to regenerate `.pinara/derived/<target>/compile_commands.json` after CubeMX updates project files.
pub type DerivedCompileDbGenerator = Arc<
    dyn Fn(
            PathBuf,
            WorkflowTargetKey,
            CancelToken,
        ) -> Pin<Box<dyn Future<Output = Result<Option<PathBuf>, String>> + Send>>
        + Send
        + Sync,
>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct CubeMxSelectionStamp {
    selection_epoch: u64,
    provider: Option<BuildProviderKind>,
    active_entry: Option<pinara_core::DiscoveredProjectEntry>,
    selected_preset: Option<String>,
    selected_target: Option<String>,
    selected_keil_target: Option<String>,
    selected_makefile_goal: Option<String>,
}

pub struct CubeMxWorkbenchState {
    pub detected_ioc_files: Vec<PathBuf>,
    pub selected_ioc: Option<PathBuf>,
    pub(crate) inferred_ioc_chips: Vec<(PathBuf, String)>,
    pub probe: CubeMxProbeResult,
    pub probe_epoch: u64,
    pub probe_cancel: Option<CancelToken>,
    pub scan_epoch: u64,
    pub scan_cancel: Option<CancelToken>,
    pub path_input: Entity<InputState>,
    pub suppress_input_events: bool,
    pub launching: bool,
    pub last_launched_ioc: Option<PathBuf>,
    pub pending_regeneration: Option<CubeMxRegenerationBatch>,
    pub sync_in_flight: bool,
    pub sync_epoch: u64,
    pub sync_cancel: Option<CancelToken>,
    pub regeneration_sync_count: u64,
    pub derived_provider_refresh_count: u64,
    pub last_sync_notice: Option<String>,
    pub derived_compile_db_generator: Option<DerivedCompileDbGenerator>,
}

impl CubeMxWorkbenchState {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<PinaraWorkbench>,
    ) -> (Self, Vec<Subscription>) {
        let path_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("workbench.workflow.cubemx_settings_placeholder"))
        });
        let sub = cx.subscribe_in(&path_input, window, |wb, entity, event, window, cx| {
            if wb.cubemx_state.suppress_input_events {
                return;
            }
            match event {
                InputEvent::Change => {
                    let raw = entity.read(cx).value().to_string();
                    let trimmed = raw.trim();
                    let next = (!trimmed.is_empty()).then(|| PathBuf::from(trimmed));
                    wb.tools_settings
                        .draft_config
                        .set_host_tool_path(HostToolKind::Stm32CubeMx, next);
                    wb.tools_settings.recompute_dirty();
                    cx.notify();
                }
                InputEvent::PressEnter { .. } | InputEvent::Blur => {
                    wb.probe_cubemx_installation(window, cx);
                }
                InputEvent::Focus => {}
            }
        });

        (
            Self {
                detected_ioc_files: Vec::new(),
                selected_ioc: None,
                inferred_ioc_chips: Vec::new(),
                probe: CubeMxProbeResult::default(),
                probe_epoch: 0,
                probe_cancel: None,
                scan_epoch: 0,
                scan_cancel: None,
                path_input,
                suppress_input_events: false,
                launching: false,
                last_launched_ioc: None,
                pending_regeneration: None,
                sync_in_flight: false,
                sync_epoch: 0,
                sync_cancel: None,
                regeneration_sync_count: 0,
                derived_provider_refresh_count: 0,
                last_sync_notice: None,
                derived_compile_db_generator: None,
            },
            vec![sub],
        )
    }

    pub fn refresh_placeholder(&self, window: &mut Window, cx: &mut Context<PinaraWorkbench>) {
        self.path_input.update(cx, |state, cx| {
            state.set_placeholder(
                tr!("workbench.workflow.cubemx_settings_placeholder"),
                window,
                cx,
            );
        });
    }

    pub fn sync_input_value(
        &mut self,
        value: String,
        window: &mut Window,
        cx: &mut Context<PinaraWorkbench>,
    ) {
        self.suppress_input_events = true;
        self.path_input
            .update(cx, |state, cx| state.set_value(value, window, cx));
        self.suppress_input_events = false;
    }

    pub fn reset_for_workspace(&mut self) {
        if let Some(cancel) = self.scan_cancel.take() {
            cancel.cancel();
        }
        if let Some(cancel) = self.sync_cancel.take() {
            cancel.cancel();
        }
        self.scan_epoch = self.scan_epoch.saturating_add(1);
        self.sync_epoch = self.sync_epoch.saturating_add(1);
        self.detected_ioc_files.clear();
        self.selected_ioc = None;
        self.inferred_ioc_chips.clear();
        self.launching = false;
        self.last_launched_ioc = None;
        self.pending_regeneration = None;
        self.sync_in_flight = false;
        self.last_sync_notice = None;
    }
}

impl Drop for CubeMxWorkbenchState {
    fn drop(&mut self) {
        if let Some(c) = self.probe_cancel.take() {
            c.cancel();
        }
        if let Some(c) = self.scan_cancel.take() {
            c.cancel();
        }
        if let Some(c) = self.sync_cancel.take() {
            c.cancel();
        }
    }
}

impl PinaraWorkbench {
    #[allow(dead_code)]
    pub fn detected_ioc_files(&self) -> &[PathBuf] {
        &self.cubemx_state.detected_ioc_files
    }

    pub fn active_ioc_relative_path(&self) -> Option<&Path> {
        if let Some(sel) = self.cubemx_state.selected_ioc.as_deref() {
            let key = FilePathKey::from_path(sel);
            if let Some(found) = self
                .cubemx_state
                .detected_ioc_files
                .iter()
                .find(|p| FilePathKey::from_path(p) == key)
            {
                return Some(found.as_path());
            }
        }
        if let Some(entry) = self.active_project_entry() {
            for parent in entry.project_file.ancestors().skip(1) {
                let key = FilePathKey::from_path(parent);
                let mut matching = self.cubemx_state.detected_ioc_files.iter().filter(|ioc| {
                    ioc.parent()
                        .is_some_and(|p| FilePathKey::from_path(p) == key)
                });
                if let Some(ioc) = matching.next() {
                    return matching.next().is_none().then_some(ioc.as_path());
                }
            }
        }
        match self.cubemx_state.detected_ioc_files.as_slice() {
            [ioc] => Some(ioc.as_path()),
            _ => None,
        }
    }

    pub fn active_ioc_full_path(&self) -> Option<PathBuf> {
        let root = self.workspace_root_path()?;
        let rel = self.active_ioc_relative_path()?;
        Some(strip_windows_verbatim_prefix(root).join(rel))
    }

    pub fn select_workspace_ioc(&mut self, relative_ioc: PathBuf, cx: &mut Context<Self>) {
        if self.flash_panel.is_running()
            || self.is_workflow_running()
            || self.debug_panel.has_active_session()
        {
            return;
        }
        let key = FilePathKey::from_path(&relative_ioc);
        if self
            .cubemx_state
            .detected_ioc_files
            .iter()
            .any(|p| FilePathKey::from_path(p) == key)
        {
            self.cubemx_state.selected_ioc = Some(relative_ioc);
            self.invalidate_device_inspection();
            cx.notify();
        }
    }

    #[allow(dead_code)]
    pub fn cubemx_probe_result(&self) -> &CubeMxProbeResult {
        &self.cubemx_state.probe
    }

    /// Unified `T2` + `B2-05` `STM32CubeMX` executable resolution:
    /// respects explicit invalid override errors first, then `CubeMxProbeResult`, then `T2` `HostToolKind::Stm32CubeMx`.
    pub fn resolved_cubemx_executable(&self) -> Option<PathBuf> {
        if self.cubemx_state.probe.error.is_some() {
            return None;
        }
        self.cubemx_state
            .probe
            .resolved_path
            .clone()
            .or_else(|| self.ready_host_tool_path(HostToolKind::Stm32CubeMx))
    }

    #[allow(dead_code)]
    pub fn cubemx_regeneration_sync_count(&self) -> u64 {
        self.cubemx_state.regeneration_sync_count
    }

    #[allow(dead_code)]
    pub fn cubemx_derived_provider_refresh_count(&self) -> u64 {
        self.cubemx_state.derived_provider_refresh_count
    }

    /// Registers a derived `compile_commands.json` generator for non-CMake providers (`Keil` / `Makefile`).
    #[allow(dead_code)]
    pub fn set_derived_compile_db_generator(&mut self, generator: DerivedCompileDbGenerator) {
        self.cubemx_state.derived_compile_db_generator = Some(generator);
    }

    fn capture_cubemx_selection_stamp(&self) -> CubeMxSelectionStamp {
        CubeMxSelectionStamp {
            selection_epoch: self.cmake_project.selection_epoch,
            provider: self.active_build_provider(),
            active_entry: self.cmake_project.active_entry.clone(),
            selected_preset: self.cmake_project.selected_preset.clone(),
            selected_target: self.cmake_project.selected_target.clone(),
            selected_keil_target: self.cmake_project.selected_keil_target.clone(),
            selected_makefile_goal: self.cmake_project.selected_makefile_goal.clone(),
        }
    }

    fn matches_cubemx_selection_stamp(&self, stamp: &CubeMxSelectionStamp) -> bool {
        self.cmake_project.selection_epoch == stamp.selection_epoch
            && self.active_build_provider() == stamp.provider
            && self.cmake_project.active_entry == stamp.active_entry
            && self.cmake_project.selected_preset == stamp.selected_preset
            && self.cmake_project.selected_target == stamp.selected_target
            && self.cmake_project.selected_keil_target == stamp.selected_keil_target
            && self.cmake_project.selected_makefile_goal == stamp.selected_makefile_goal
    }

    pub(crate) fn cancel_in_flight_cubemx_sync(&mut self) {
        self.cubemx_state.selected_ioc = None;
        self.invalidate_device_inspection();
        if let Some(cancel) = self.cubemx_state.sync_cancel.take() {
            cancel.cancel();
        }
        if self.cubemx_state.sync_in_flight {
            self.cubemx_state.sync_epoch = self.cubemx_state.sync_epoch.saturating_add(1);
            self.cubemx_state.sync_in_flight = false;
        }
    }

    fn should_defer_cubemx_provider_refresh(&self) -> bool {
        self.is_building()
            || self.cmake_project.configuring
            || self.cmake_project.inspecting
            || self.cubemx_state.sync_in_flight
            || self.is_workflow_running()
            || self.flash_panel.is_running()
    }

    fn build_cubemx_discovery_options(&self) -> CubeMxDiscoveryOptions {
        let mut opts = match &self.tools_settings.discovery_override {
            Some(ov) => CubeMxDiscoveryOptions {
                search_path_env: ov.search_path_env.clone(),
                extra_search_dirs: ov.extra_search_dirs.clone(),
                include_system_common_dirs: ov.include_system_common_dirs,
                include_cmd_shims: ov.include_cmd_shims,
            },
            None => CubeMxDiscoveryOptions::default(),
        };
        for dir in self
            .tools_settings
            .draft_config
            .st_search_dirs
            .iter()
            .chain(self.tools_settings.draft_config.extra_search_dirs.iter())
        {
            if !opts.extra_search_dirs.contains(dir) {
                opts.extra_search_dirs.push(dir.clone());
            }
        }
        opts
    }

    pub fn probe_cubemx_installation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(prev) = self.cubemx_state.probe_cancel.take() {
            prev.cancel();
        }
        self.cubemx_state.probe_epoch = self.cubemx_state.probe_epoch.saturating_add(1);
        let probe_epoch = self.cubemx_state.probe_epoch;
        let cancel = CancelToken::new();
        self.cubemx_state.probe_cancel = Some(cancel.clone());

        let configured = self
            .tools_settings
            .draft_config
            .configured_host_tool_path(HostToolKind::Stm32CubeMx)
            .map(Path::to_path_buf);
        let opts = self.build_cubemx_discovery_options();
        let job = self
            .runtime
            .handle()
            .spawn(discover_cubemx(configured, opts, cancel));

        let io_id = self.alloc_io_task_id();
        let task = cx.spawn_in(window, async move |this, window| {
            let Ok(probe) = job.await else {
                return;
            };
            let _ = this.update_in(window, |this, window, cx| {
                this.io_tasks.remove(&io_id);
                if this.cubemx_state.probe_epoch != probe_epoch {
                    return;
                }
                this.cubemx_state.probe_cancel = None;
                let has_manual = this
                    .tools_settings
                    .draft_config
                    .configured_host_tool_path(HostToolKind::Stm32CubeMx);
                let display_val = has_manual
                    .or(probe.resolved_path.as_deref())
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                this.cubemx_state.probe = probe;
                if has_manual.is_none() {
                    this.cubemx_state.sync_input_value(display_val, window, cx);
                }
                cx.notify();
            });
        });
        self.io_tasks.insert(io_id, task);
    }

    pub fn set_cubemx_configured_path(
        &mut self,
        path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let normalized = path.and_then(|p| {
            let trimmed = p.to_string_lossy().trim().to_string();
            (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
        });
        let input_text = normalized
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        self.tools_settings
            .draft_config
            .set_host_tool_path(HostToolKind::Stm32CubeMx, normalized);
        self.tools_settings.recompute_dirty();
        self.cubemx_state.sync_input_value(input_text, window, cx);
        self.probe_cubemx_installation(window, cx);
        cx.notify();
    }

    pub fn browse_cubemx_executable(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr!("workbench.workflow.cubemx_prompt_exe").into()),
        });
        let view = cx.entity();
        cx.spawn_in(window, async move |_, window| {
            let selected = prompt.await.ok()?.ok()??.into_iter().next()?;
            let _ = window.update(|window, cx| {
                view.update(cx, |this, cx| {
                    this.set_cubemx_configured_path(Some(selected), window, cx);
                });
            });
            Some(())
        })
        .detach();
    }

    /// Refreshes detected `*.ioc` files for the active workspace asynchronously.
    pub fn refresh_workspace_ioc_files(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.workspace.as_ref() else {
            self.cubemx_state.detected_ioc_files.clear();
            self.cubemx_state.selected_ioc = None;
            self.cubemx_state.inferred_ioc_chips.clear();
            return;
        };

        if self.cubemx_state.detected_ioc_files.is_empty() && !ws.markers.ioc_files.is_empty() {
            self.cubemx_state.detected_ioc_files =
                ws.markers.ioc_files.iter().map(PathBuf::from).collect();
            if let Some(watcher) = &self.file_watcher {
                let roots = pinara_core::ioc_project_roots_from_relative_iocs(
                    &ws.root_path,
                    &self.cubemx_state.detected_ioc_files,
                );
                watcher.set_cubemx_project_roots(self.workspace_epoch, roots);
            }
        }

        if let Some(prev) = self.cubemx_state.scan_cancel.take() {
            prev.cancel();
        }
        self.cubemx_state.scan_epoch = self.cubemx_state.scan_epoch.saturating_add(1);
        let scan_epoch = self.cubemx_state.scan_epoch;
        let ws_epoch = self.workspace_epoch;
        let root = ws.root_path.clone();
        let root_for_roots = root.clone();
        let cancel = CancelToken::new();
        self.cubemx_state.scan_cancel = Some(cancel.clone());
        self.cubemx_state.inferred_ioc_chips.clear();
        self.invalidate_device_inspection();

        let job = self.runtime.handle().spawn(async move {
            let iocs = scan_workspace_ioc_files(root.clone(), cancel.clone()).await;
            let mut chips = Vec::new();
            for ioc in &iocs {
                let read = tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    tokio::fs::read_to_string(root.join(ioc)),
                );
                let text = tokio::select! {
                    _ = cancel.cancelled() => break,
                    result = read => result,
                };
                if let Ok(Ok(text)) = text
                    && let Some(chip) = pinara_core::infer_chip_name_from_cube_ioc(&text)
                {
                    chips.push((ioc.clone(), chip));
                }
            }
            (iocs, chips)
        });
        cx.spawn(async move |this, cx| {
            let Ok((iocs, chips)) = job.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.workspace_epoch != ws_epoch || this.cubemx_state.scan_epoch != scan_epoch {
                    return;
                }
                this.cubemx_state.scan_cancel = None;
                if let Some(watcher) = &this.file_watcher {
                    let roots =
                        pinara_core::ioc_project_roots_from_relative_iocs(&root_for_roots, &iocs);
                    watcher.set_cubemx_project_roots(this.workspace_epoch, roots);
                }
                let keep_selected = this.cubemx_state.selected_ioc.as_ref().and_then(|sel| {
                    let key = FilePathKey::from_path(sel);
                    iocs.iter()
                        .find(|p| FilePathKey::from_path(p) == key)
                        .cloned()
                });
                this.cubemx_state.selected_ioc = keep_selected;
                if let Some(ws) = this.workspace.as_mut() {
                    ws.markers.ioc_files = iocs
                        .iter()
                        .filter(|p| p.components().count() == 1)
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect();
                }
                this.cubemx_state.detected_ioc_files = iocs;
                this.cubemx_state.inferred_ioc_chips = chips;
                this.invalidate_device_inspection();
                cx.notify();
            });
        })
        .detach();
    }

    /// Primary entrypoint for「用 CubeMX 打开 `.ioc`」(`B2-05` §3.3.2):
    /// - When `STM32CubeMX.exe` is missing or invalid, opens Toolchain Settings directly and focuses the CubeMX path field.
    /// - When `STM32CubeMX.exe` is ready, launches it detached off the UI thread with the selected `.ioc` file.
    pub fn open_ioc_in_cubemx(
        &mut self,
        ioc_override: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ws_root) = self
            .workspace_root_path()
            .map(strip_windows_verbatim_prefix)
        else {
            return;
        };

        let Some(ioc_full) = ioc_override
            .map(|p| if p.is_absolute() { p } else { ws_root.join(p) })
            .or_else(|| self.active_ioc_full_path())
        else {
            self.status_notice = tr!("workbench.workflow.status_cubemx_no_ioc").to_string();
            cx.notify();
            return;
        };

        let Some(cubemx_exe) = self.resolved_cubemx_executable() else {
            let notice = tr!("workbench.workflow.status_cubemx_locate_in_settings").to_string();
            self.status_notice = notice.clone();
            self.push_log(tr!("workbench.workflow.log_cubemx_event", msg = &notice));
            self.open_settings_modal(Some(SettingsPage::Toolchain), window, cx);
            let input_entity = self.cubemx_state.path_input.clone();
            window.defer(cx, move |window, cx| {
                input_entity.update(cx, |input, cx| input.focus(window, cx));
            });
            cx.notify();
            return;
        };

        if self.cubemx_state.launching {
            return;
        }
        let ioc_label = ioc_full
            .strip_prefix(&ws_root)
            .unwrap_or(&ioc_full)
            .display()
            .to_string();
        self.cubemx_state.launching = true;
        self.status_notice = tr!(
            "workbench.workflow.status_cubemx_launching",
            ioc = &ioc_label
        );
        cx.notify();

        let ws_epoch = self.workspace_epoch;
        let ioc_for_record = ioc_full.clone();
        let job = self
            .runtime
            .handle()
            .spawn(launch_cubemx_ioc(cubemx_exe, ioc_full, ws_root));
        cx.spawn(async move |this, cx| {
            let outcome = job
                .await
                .map_err(|e| PinaraError::InvalidState(e.to_string()))
                .and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                if this.workspace_epoch != ws_epoch {
                    return;
                }
                this.cubemx_state.launching = false;
                match outcome {
                    Ok(_pid) => {
                        this.cubemx_state.last_launched_ioc = Some(ioc_for_record);
                        let msg = tr!(
                            "workbench.workflow.status_cubemx_launched",
                            ioc = &ioc_label
                        );
                        this.status_notice = msg.clone();
                        this.push_log(tr!("workbench.workflow.log_cubemx_event", msg = &msg));
                    }
                    Err(err) => {
                        let msg = tr!("workbench.workflow.status_cubemx_launch_failed", err = err);
                        this.status_notice = msg.clone();
                        this.push_log(tr!("workbench.workflow.log_cubemx_event", msg = &msg));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Handles a debounced `WatchEvent::CubeMxRegenerated` batch (`B2-05` §3.3.2):
    /// 1. Reconciles any open tabs overlapping the regenerated files (smooth reload for clean tabs,
    ///    non-destructive conflict banner for dirty tabs);
    /// 2. Defers build-fact refresh if a build/configure/workflow is currently active;
    /// 3. Dispatches provider-appropriate background refresh (CMake Reconfigure + File API + clangd
    ///    reload, or Keil/Makefile rescan + derived compile DB regeneration + clangd reload).
    pub(crate) fn handle_cubemx_regenerated(
        &mut self,
        epoch: WorkspaceEpoch,
        batch: CubeMxRegenerationBatch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if epoch != self.workspace_epoch || batch.is_empty() {
            return;
        }

        self.refresh_workspace_ioc_files(cx);
        self.reconcile_open_tabs_for_cubemx_batch(&batch, window, cx);

        if self.should_defer_cubemx_provider_refresh() {
            match &mut self.cubemx_state.pending_regeneration {
                Some(existing) => existing.merge_from(batch),
                None => self.cubemx_state.pending_regeneration = Some(batch),
            }
            let count = self
                .cubemx_state
                .pending_regeneration
                .as_ref()
                .map_or(0, CubeMxRegenerationBatch::total_changed_count);
            let msg = tr!(
                "workbench.workflow.status_cubemx_regen_deferred",
                count = count
            );
            self.cubemx_state.last_sync_notice = Some(msg.clone());
            self.status_notice = msg.clone();
            self.push_log(tr!("workbench.workflow.log_cubemx_event", msg = &msg));
            cx.notify();
            return;
        }

        self.execute_cubemx_provider_refresh(batch, cx);
    }

    /// Drains any `CubeMxRegenerationBatch` that was deferred while a build/configure/flash/workflow ran.
    pub(crate) fn drain_deferred_cubemx_regeneration(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drain_deferred_cubemx_regeneration_headless(cx);
    }

    /// Headless drain entrypoint safe to invoke from any terminal workflow/build/configure/flash transition.
    pub(crate) fn drain_deferred_cubemx_regeneration_headless(&mut self, cx: &mut Context<Self>) {
        if self.should_defer_cubemx_provider_refresh() {
            return;
        }
        if let Some(batch) = self.cubemx_state.pending_regeneration.take() {
            self.execute_cubemx_provider_refresh(batch, cx);
        }
    }

    fn reconcile_open_tabs_for_cubemx_batch(
        &mut self,
        batch: &CubeMxRegenerationBatch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut overlapping_tabs = Vec::new();
        for changed_path in batch.all_paths() {
            let key = FilePathKey::from_path(changed_path);
            if let Some((&doc_id, tab)) = self.tabs.iter().find(|(_, t)| t.meta.path_key == key) {
                if tab.is_saving || tab.pending_reload.is_some() {
                    continue;
                }
                overlapping_tabs.push((
                    doc_id,
                    tab.meta.path.clone(),
                    tab.meta.disk_fingerprint.clone(),
                    tab.meta.encoding,
                    tab.meta.is_dirty() || tab.editor.is_composing(cx),
                    tab.editor.snapshot_text(cx),
                ));
            }
        }

        if overlapping_tabs.is_empty() {
            return;
        }

        let ws_epoch = self.workspace_epoch;
        let handle = self.runtime.handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.spawn(async move {
            let mut diverged = Vec::new();
            for (doc_id, path, known_fp, encoding, was_dirty, buffer_text) in overlapping_tabs {
                if let Ok(bytes) = tokio::fs::read(&path).await {
                    let disk_fp = DiskFingerprint::from_bytes(&bytes);
                    if disk_fp != known_fp {
                        let disk_meta = read_disk_metadata(&path).await;
                        let diff = if was_dirty {
                            diff_buffer_against_disk(&path, encoding, &buffer_text, 12)
                                .await
                                .ok()
                                .map(|s| s.headline())
                        } else {
                            None
                        };
                        diverged.push((doc_id, path, disk_fp, disk_meta, encoding, diff));
                    }
                }
            }
            let _ = tx.send(diverged);
        });

        let io_id = self.alloc_io_task_id();
        let task = cx.spawn_in(window, async move |this, window| {
            let Ok(diverged) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, window, cx| {
                this.io_tasks.remove(&io_id);
                if this.workspace_epoch != ws_epoch {
                    return;
                }
                for (doc_id, path, disk_fp, disk_meta, encoding, precomputed_diff) in diverged {
                    let (is_saving, is_dirty, same_fp) = {
                        let Some(tab) = this.tabs.get_mut(&doc_id) else {
                            continue;
                        };
                        if tab.pending_reload.is_some() {
                            continue;
                        }
                        tab.meta.disk_metadata = disk_meta;
                        (
                            tab.is_saving,
                            tab.meta.is_dirty() || tab.editor.is_composing(cx),
                            tab.meta.disk_fingerprint == disk_fp,
                        )
                    };
                    if is_saving || same_fp {
                        continue;
                    }
                    this.mark_document_changed(&path);
                    if !is_dirty {
                        if let Some(tab) = this.tabs.get_mut(&doc_id) {
                            tab.meta.mark_external_change(ExternalChangeKind::Modified);
                        }
                        this.external_reload_count = this.external_reload_count.saturating_add(1);
                        this.open_or_reload_path_inner(
                            path,
                            Some(doc_id),
                            Some(encoding),
                            false,
                            window,
                            cx,
                        );
                    } else {
                        if let Some(tab) = this.tabs.get_mut(&doc_id) {
                            tab.meta.mark_external_change(ExternalChangeKind::Modified);
                        }
                        let is_active = this.tab_strip.active_id() == Some(doc_id);
                        let already_save_conflict = matches!(
                            &this.document_banner,
                            Some(DocumentBanner::ExternalConflict { doc_id: cur_id, .. })
                                if *cur_id == doc_id
                        );
                        if !already_save_conflict && (is_active || this.document_banner.is_none()) {
                            this.document_banner = Some(DocumentBanner::ExternalModified {
                                doc_id,
                                path,
                                diff_headline: precomputed_diff,
                            });
                        }
                        cx.notify();
                    }
                }
            });
        });
        self.io_tasks.insert(io_id, task);
    }

    fn execute_cubemx_provider_refresh(
        &mut self,
        batch: CubeMxRegenerationBatch,
        cx: &mut Context<Self>,
    ) {
        if self.cmake_project.ambiguous_entries || self.cmake_project.entry_selection_missing {
            let msg = tr!("workbench.workflow.status_cubemx_regen_readonly").to_string();
            self.cubemx_state.last_sync_notice = Some(msg.clone());
            self.status_notice = msg.clone();
            self.push_log(tr!("workbench.workflow.log_cubemx_event", msg = &msg));
            self.refresh_cmake_workspace_readonly_headless(cx);
            return;
        }
        let provider = self
            .active_build_provider()
            .map(WorkflowProviderKind::from)
            .unwrap_or_else(|| {
                WorkflowProviderKind::from_provider_id(
                    &self.cmake_project.project_config.build.provider,
                )
            });
        let has_active_cfg = self.cmake_project.active_configure_preset().is_some()
            || !batch.build_descriptors.is_empty();
        let plan =
            plan_cubemx_provider_refresh(self.cmake_project.trust_state, &provider, has_active_cfg);
        let changed_count = batch.total_changed_count();

        match plan {
            CubeMxRefreshPlan::ReadonlyRescanOnly => {
                let msg = tr!("workbench.workflow.status_cubemx_regen_readonly").to_string();
                self.cubemx_state.last_sync_notice = Some(msg.clone());
                self.status_notice = msg.clone();
                self.push_log(tr!("workbench.workflow.log_cubemx_event", msg = &msg));
                self.refresh_cmake_workspace_readonly_headless(cx);
            }
            CubeMxRefreshPlan::CmakeReconfigureAndReloadClangd => {
                self.run_cubemx_cmake_reconfigure_and_clangd_reload(changed_count, cx);
            }
            CubeMxRefreshPlan::RebuildDerivedCompileDbAndReloadClangd { provider } => {
                self.run_cubemx_derived_provider_refresh(provider, changed_count, cx);
            }
        }
    }

    fn run_cubemx_cmake_reconfigure_and_clangd_reload(
        &mut self,
        changed_count: usize,
        cx: &mut Context<Self>,
    ) {
        let Some((ws_id, source_dir)) = self
            .workspace
            .as_ref()
            .map(|w| (w.workspace_id, w.root_path.clone()))
        else {
            return;
        };
        let Ok(frontend) = self.build_frontend() else {
            self.refresh_cmake_workspace_readonly_headless(cx);
            return;
        };

        if let Some(prev) = self.cubemx_state.sync_cancel.take() {
            prev.cancel();
        }
        self.cubemx_state.sync_epoch = self.cubemx_state.sync_epoch.saturating_add(1);
        let sync_epoch = self.cubemx_state.sync_epoch;
        let ws_epoch = self.workspace_epoch;
        let stamp = self.capture_cubemx_selection_stamp();
        let cancel = CancelToken::new();
        self.cubemx_state.sync_cancel = Some(cancel.clone());
        self.cubemx_state.sync_in_flight = true;

        let msg = tr!(
            "workbench.workflow.status_cubemx_regen_reconfiguring",
            count = changed_count
        );
        self.cubemx_state.last_sync_notice = Some(msg.clone());
        self.status_notice = msg.clone();
        self.push_log(tr!("workbench.workflow.log_cubemx_event", msg = &msg));
        cx.notify();

        let task_id = TaskId(self.next_task_id);
        self.next_task_id += 1;
        let current_selected_preset = self.cmake_project.selected_preset.clone();
        let sdk = self.tools_settings.esp_idf.sdk.clone();
        let resolve_ctx = self.build_cmake_toolchain_resolve_context();
        let build_locks = self.runtime.build_dir_locks();
        let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::channel(128);

        let job = self.runtime.handle().spawn(async move {
            let inspection = inspect_cmake_workspace_with_context(
                source_dir.clone(),
                sdk.as_ref(),
                resolve_ctx,
                cancel.clone(),
            )
            .await?;
            let selected = current_selected_preset.or_else(|| inspection.selected_preset.clone());
            let Some(preset) = selected
                .as_deref()
                .and_then(|name| inspection.presets.find_configure_preset(name).cloned())
            else {
                return Ok((inspection, selected, None));
            };

            let req = CmakeConfigureRequest {
                task_id,
                workspace_id: ws_id,
                workspace_epoch: ws_epoch,
                timeout: frontend.configure_timeout(),
                frontend,
                source_dir,
                preset,
            };
            let outcome = configure_preset_and_read_file_api_locked(
                req,
                &build_locks,
                cancel,
                Some(chunk_tx),
            )
            .await?;
            Ok::<_, PinaraError>((inspection, selected, Some(outcome)))
        });

        let io_id = self.alloc_io_task_id();
        let stamp_for_stream = stamp.clone();
        let task = cx.spawn(async move |this, cx| {
            while let Some(chunk) = chunk_rx.recv().await {
                let prefix = match chunk.stream {
                    OutputStream::Stdout => "[cubemx:cmake]",
                    OutputStream::Stderr => "[cubemx:cmake:err]",
                };
                let lines: Vec<String> = chunk
                    .text_lossy
                    .lines()
                    .map(|l| format!("{prefix} {l}"))
                    .collect();
                if lines.is_empty() {
                    continue;
                }
                if this
                    .update(cx, |this, cx| {
                        if this.workspace_epoch == ws_epoch
                            && this.cubemx_state.sync_epoch == sync_epoch
                            && this.matches_cubemx_selection_stamp(&stamp_for_stream)
                        {
                            for line in lines {
                                this.push_log(line);
                            }
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }

            let Ok(res) = job.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.io_tasks.remove(&io_id);
                if this.workspace_epoch != ws_epoch || this.cubemx_state.sync_epoch != sync_epoch {
                    return;
                }
                this.cubemx_state.sync_in_flight = false;
                this.cubemx_state.sync_cancel = None;
                if !this.matches_cubemx_selection_stamp(&stamp) {
                    cx.notify();
                    this.drain_deferred_cubemx_regeneration_headless(cx);
                    return;
                }

                match res {
                    Ok((inspection, next_preset, maybe_outcome)) => {
                        this.cmake_project.presets = Some(inspection.presets);
                        this.cmake_project.selected_preset = next_preset.clone();
                        this.cmake_project.project_config.build.configure_preset = next_preset;
                        this.cmake_project.recompute_dirty();
                        this.cmake_project.effective_build_dir = inspection.effective_build_dir;
                        this.cmake_project.detected_toolchain_files =
                            inspection.detected_toolchain_files;

                        if let Some(outcome) = maybe_outcome {
                            this.apply_build_diagnostics(outcome.diagnostics, cx);
                            if outcome.process_result.is_success() {
                                if let Some(snap) = outcome.snapshot {
                                    let resolved_target = this.cmake_project.resolve_target_selection(&snap);
                                    this.cmake_project.selected_target = resolved_target.clone();
                                    this.cmake_project.project_config.build.target =
                                        resolved_target;
                                    this.cmake_project.recompute_dirty();
                                    this.cmake_project.effective_build_dir =
                                        Some(snap.build_dir.clone());
                                    this.cmake_project.toolchain_verification =
                                        outcome.toolchain_verification.clone();
                                    let mut verification_failed_error: Option<String> = None;
                                    if !this.cmake_project.project_config.build.is_esp_idf() {
                                        if let Some(verif) = &outcome.toolchain_verification {
                                            if !verif.is_fully_consistent() {
                                                let discrepancies = verif.discrepancy_messages();
                                                for msg in &discrepancies {
                                                    this.push_log(tr!(
                                                        "workbench.build.log_cmake_warning",
                                                        msg = msg
                                                    ));
                                                }
                                                verification_failed_error = Some(tr!(
                                                    "engine.cmake.toolchain_lock_unsatisfied_stopped",
                                                    details = discrepancies.join("; ")
                                                ));
                                            }
                                        } else if let ToolchainConsistencyStatus::Mismatch {
                                            detail,
                                            ..
                                        } = snap.check_arm_gcc_consistency(
                                            this.ready_tool_path(ToolKind::ArmGcc).as_deref(),
                                        ) {
                                            this.push_log(tr!(
                                                "workbench.build.log_cmake_warning",
                                                msg = detail
                                            ));
                                        }
                                    }
                                    this.cmake_project.file_api = Some(snap);
                                    this.cmake_project.file_api_error = None;
                                    if this.cmake_project.selected_target.is_some()
                                        && this.cmake_project.active_target_model().is_none()
                                        && verification_failed_error.is_none()
                                    {
                                        verification_failed_error = Some(tr!("workbench.build.reselect_target").to_string());
                                        this.reconcile_lsp_session(false, cx);
                                    }
                                    if let Some(err_msg) = verification_failed_error {
                                        this.cmake_project.last_configure_error = Some(err_msg.clone());
                                        this.cubemx_state.last_sync_notice = Some(err_msg.clone());
                                        this.status_notice = err_msg.clone();
                                        this.push_log(tr!(
                                            "workbench.workflow.log_cubemx_event",
                                            msg = &err_msg
                                        ));
                                    } else {
                                        this.cubemx_state.regeneration_sync_count =
                                            this.cubemx_state.regeneration_sync_count.saturating_add(1);

                                        this.reconcile_lsp_session(true, cx);
                                        this.cmake_project.last_configure_error = None;
                                        let done_msg =
                                            tr!("workbench.workflow.status_cubemx_regen_synced")
                                                .to_string();
                                        this.cubemx_state.last_sync_notice = Some(done_msg.clone());
                                        this.status_notice = done_msg.clone();
                                        this.push_log(tr!(
                                            "workbench.workflow.log_cubemx_event",
                                            msg = &done_msg
                                        ));
                                    }
                                } else {
                                    let err = outcome.file_api_error.unwrap_or_else(|| {
                                        tr!("workbench.build.cmake_file_api_parse_failed")
                                            .to_string()
                                    });
                                    this.cmake_project.file_api = None;
                                    this.cmake_project.file_api_error = Some(err.clone());
                                    this.cubemx_state.last_sync_notice = Some(err.clone());
                                    this.status_notice = err.clone();
                                    this.push_log(tr!(
                                        "workbench.build.log_cmake_warning",
                                        msg = err
                                    ));
                                    this.reconcile_lsp_session(false, cx);
                                }
                            } else {
                                let status_desc = match outcome.process_result.status {
                                    ProcessExitStatus::Exited(code) => {
                                        tr!("workbench.build.process_exit_code", code = code)
                                    }
                                    ProcessExitStatus::TimedOut => {
                                        tr!("workbench.build.process_timed_out").to_string()
                                    }
                                    ProcessExitStatus::Cancelled => {
                                        tr!("workbench.build.process_cancelled").to_string()
                                    }
                                    ProcessExitStatus::SpawnFailed(e) => {
                                        tr!("workbench.build.process_spawn_failed", err = e)
                                    }
                                    ProcessExitStatus::Terminated => {
                                        tr!("workbench.build.process_terminated").to_string()
                                    }
                                };
                                let preset_label = this
                                    .cmake_project
                                    .selected_preset
                                    .clone()
                                    .unwrap_or_default();
                                let fail_msg = tr!(
                                    "workbench.build.cmake_configure_failed",
                                    preset = preset_label,
                                    status = status_desc
                                );
                                this.cmake_project.last_configure_error = Some(fail_msg.clone());
                                this.cubemx_state.last_sync_notice = Some(fail_msg.clone());
                                this.status_notice = fail_msg.clone();
                                this.push_log(tr!(
                                    "workbench.workflow.log_cubemx_event",
                                    msg = &fail_msg
                                ));
                            }
                        } else {
                            this.cmake_project.file_api = None;
                            this.cmake_project.effective_build_dir = None;
                            let msg = tr!("workbench.build.cmake_preset_missing").to_string();
                            this.cubemx_state.last_sync_notice = Some(msg.clone());
                            this.status_notice = msg;
                            this.reconcile_lsp_session(false, cx);
                        }
                    }
                    Err(PinaraError::Cancelled(_)) => {}
                    Err(err) => {
                        let msg = err.to_string();
                        this.cubemx_state.last_sync_notice = Some(msg.clone());
                        this.status_notice = msg.clone();
                        this.push_log(tr!("workbench.workflow.log_cubemx_event", msg = &msg));
                    }
                }

                cx.notify();
                this.drain_deferred_cubemx_regeneration_headless(cx);
            });
        });
        self.io_tasks.insert(io_id, task);
    }

    fn run_cubemx_derived_provider_refresh(
        &mut self,
        provider: WorkflowProviderKind,
        changed_count: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(ws_root) = self
            .workspace_root_path()
            .map(strip_windows_verbatim_prefix)
        else {
            return;
        };
        if let Some(prev) = self.cubemx_state.sync_cancel.take() {
            prev.cancel();
        }
        self.cubemx_state.sync_epoch = self.cubemx_state.sync_epoch.saturating_add(1);
        let sync_epoch = self.cubemx_state.sync_epoch;
        let ws_epoch = self.workspace_epoch;
        let stamp = self.capture_cubemx_selection_stamp();
        let cancel = CancelToken::new();
        self.cubemx_state.sync_cancel = Some(cancel.clone());
        self.cubemx_state.sync_in_flight = true;

        let msg = tr!(
            "workbench.workflow.status_cubemx_regen_derived_sync",
            count = changed_count,
            provider = provider.display_name()
        );
        self.cubemx_state.last_sync_notice = Some(msg.clone());
        self.status_notice = msg.clone();
        self.push_log(tr!("workbench.workflow.log_cubemx_event", msg = &msg));
        cx.notify();

        let target_key = self.active_workflow_target_key();
        let generator = self.cubemx_state.derived_compile_db_generator.clone();
        let entry_override = self
            .cmake_project
            .explicit_entry_override
            .clone()
            .or_else(|| self.active_project_entry().cloned());
        let selected_keil_target = self.cmake_project.selected_keil_target.clone();
        let selected_makefile_goal = self.cmake_project.selected_makefile_goal.clone();
        let toolchains = self.resolved_provider_toolchains();
        let sdk = self.tools_settings.esp_idf.sdk.clone();
        let provider_for_job = provider.clone();

        let job = self.runtime.handle().spawn(async move {
            if let Some(gen_fn) = generator {
                let _ = gen_fn(ws_root, target_key, cancel).await?;
                return Ok::<
                    (
                        Option<WorkspaceProjectInspection>,
                        Option<DerivedCompileCommandsSnapshot>,
                        Option<String>,
                    ),
                    String,
                >((None, None, None));
            }

            let inspection = inspect_workspace_project_readonly(
                ws_root.clone(),
                entry_override,
                sdk.as_ref(),
                cancel.clone(),
            )
            .await
            .map_err(|e| e.to_string())?;

            if cancel.is_cancelled() {
                return Err(tr!("engine.cmake.scan_cancelled").to_string());
            }

            let (derived_snapshot, resolved_selection) =
                match provider_for_job.to_build_provider_kind() {
                    Some(BuildProviderKind::KeilUvprojx) => {
                        if let Some(err) = &inspection.keil_parse_error {
                            return Err(err.clone());
                        }
                        let Some(project) = inspection.keil_project.clone() else {
                            return Ok((Some(inspection), None, None));
                        };
                        let target = selected_keil_target
                            .as_ref()
                            .or(inspection.selected_keil_target.as_ref())
                            .and_then(|name| project.find_target(name))
                            .cloned();
                        let Some(target) = target else {
                            return Ok((Some(inspection), None, None));
                        };
                        let resolved_name = target.target_name.clone();
                        let snap =
                            generate_keil_derived_clangd_db(ws_root, project, target, toolchains)
                                .await
                                .map_err(|e| e.to_string())?;
                        (Some(snap), Some(resolved_name))
                    }
                    Some(BuildProviderKind::Makefile) => {
                        if let Some(err) = &inspection.makefile_parse_error {
                            return Err(err.clone());
                        }
                        let Some(project) = inspection.makefile_project.clone() else {
                            return Ok((Some(inspection), None, None));
                        };
                        let Some(goal) = selected_makefile_goal
                            .or_else(|| inspection.selected_makefile_goal.clone())
                            .filter(|goal| project.goals.contains(goal))
                        else {
                            return Ok((Some(inspection), None, None));
                        };
                        let snap = generate_makefile_derived_clangd_db(
                            ws_root,
                            project,
                            goal.clone(),
                            toolchains.arm_gcc_executable,
                        )
                        .await
                        .map_err(|e| e.to_string())?;
                        (Some(snap), Some(goal))
                    }
                    _ => (None, None),
                };

            Ok((Some(inspection), derived_snapshot, resolved_selection))
        });

        let io_id = self.alloc_io_task_id();
        let task = cx.spawn(async move |this, cx| {
            let Ok(res) = job.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.io_tasks.remove(&io_id);
                if this.workspace_epoch != ws_epoch || this.cubemx_state.sync_epoch != sync_epoch {
                    return;
                }
                this.cubemx_state.sync_in_flight = false;
                this.cubemx_state.sync_cancel = None;
                if !this.matches_cubemx_selection_stamp(&stamp) {
                    cx.notify();
                    this.drain_deferred_cubemx_regeneration_headless(cx);
                    return;
                }
                match res {
                    Ok((maybe_inspection, maybe_snapshot, resolved_selection)) => {
                        if let Some(info) = maybe_inspection {
                            this.cmake_project.discovered_entries = info.discovered_entries;
                            this.cmake_project.active_entry = info.active_entry;
                            this.cmake_project.ambiguous_entries = info.ambiguous_entries;
                            this.cmake_project.entry_selection_missing =
                                info.entry_selection_missing;
                            this.cmake_project.keil_project = info.keil_project;
                            this.cmake_project.keil_parse_error = info.keil_parse_error;
                            this.cmake_project.makefile_project = info.makefile_project;
                            this.cmake_project.makefile_parse_error = info.makefile_parse_error;

                            match provider.to_build_provider_kind() {
                                Some(BuildProviderKind::KeilUvprojx) => {
                                    let next_target = resolved_selection
                                        .or_else(|| this.cmake_project.selected_keil_target.clone())
                                        .or(info.selected_keil_target);
                                    this.cmake_project.selected_keil_target = next_target.clone();
                                    this.cmake_project.project_config.build.target = next_target;
                                    this.cmake_project.recompute_dirty();
                                }
                                Some(BuildProviderKind::Makefile) => {
                                    let next_goal = resolved_selection
                                        .or_else(|| {
                                            this.cmake_project.selected_makefile_goal.clone()
                                        })
                                        .or(info.selected_makefile_goal);
                                    this.cmake_project.selected_makefile_goal = next_goal.clone();
                                    this.cmake_project.project_config.build.target = next_goal;
                                    this.cmake_project.recompute_dirty();
                                }
                                _ => {}
                            }
                            if maybe_snapshot.is_none() {
                                this.cmake_project.derived_compile_db = None;
                                this.reconcile_lsp_session(false, cx);
                                let msg = if this.cmake_project.entry_selection_missing
                                    || this.cmake_project.ambiguous_entries
                                {
                                    tr!("panels.cmake.select_entry_placeholder").to_string()
                                } else {
                                    tr!("workbench.build.reselect_target").to_string()
                                };
                                this.cubemx_state.last_sync_notice = Some(msg.clone());
                                this.status_notice = msg;
                                cx.notify();
                                this.drain_deferred_cubemx_regeneration_headless(cx);
                                return;
                            }
                        }
                        if let Some(snapshot) = maybe_snapshot {
                            this.cmake_project.derived_db_epoch =
                                this.cmake_project.derived_db_epoch.saturating_add(1);
                            this.cmake_project.generating_derived_db = false;
                            this.push_log(tr!(
                                "workbench.build.derived_db_generated_log",
                                target = snapshot.target_identity.display_summary(),
                                count = snapshot.compile_commands.entry_count,
                                path = snapshot.compile_commands.path.display()
                            ));
                            this.cmake_project.derived_compile_db = Some(snapshot);
                        }
                        this.cubemx_state.regeneration_sync_count =
                            this.cubemx_state.regeneration_sync_count.saturating_add(1);
                        this.cubemx_state.derived_provider_refresh_count = this
                            .cubemx_state
                            .derived_provider_refresh_count
                            .saturating_add(1);
                        this.reconcile_lsp_session(true, cx);
                        let done_msg =
                            tr!("workbench.workflow.status_cubemx_regen_synced").to_string();
                        this.cubemx_state.last_sync_notice = Some(done_msg.clone());
                        this.status_notice = done_msg.clone();
                        this.push_log(tr!("workbench.workflow.log_cubemx_event", msg = &done_msg));
                    }
                    Err(err) => {
                        this.cubemx_state.last_sync_notice = Some(err.clone());
                        this.status_notice = err.clone();
                        this.push_log(tr!("workbench.workflow.log_cubemx_event", msg = &err));
                    }
                }
                cx.notify();
                this.drain_deferred_cubemx_regeneration_headless(cx);
            });
        });
        self.io_tasks.insert(io_id, task);
    }

    #[inline(never)]
    pub(crate) fn render_toolbar_cubemx_button(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.settings_ui.config.embedded_module_enabled {
            return None;
        }
        if self.cubemx_state.detected_ioc_files.is_empty() {
            return None;
        }
        let active_ioc = self.active_ioc_relative_path();
        let ioc_display = active_ioc
            .map(|ioc| ioc.display().to_string())
            .unwrap_or_else(|| tr!("workbench.workflow.cubemx_select_ioc").to_string());
        let cubemx_ready = self.resolved_cubemx_executable().is_some();
        let tooltip = if cubemx_ready {
            tr!(
                "workbench.workflow.tooltip_open_cubemx_ready",
                ioc = &ioc_display
            )
        } else {
            tr!("workbench.workflow.tooltip_open_cubemx_missing").to_string()
        };

        let open_btn = Button::new("btn-toolbar-cubemx")
            .ghost()
            .xsmall()
            .compact()
            .h(px(ui::ICON_BTN_HEADER))
            .icon(PinaraIcon::FileMcu)
            .label(tr!("workbench.workflow.btn_open_cubemx_short"))
            .disabled(active_ioc.is_none())
            .loading(self.cubemx_state.launching || self.cubemx_state.sync_in_flight)
            .tooltip(tooltip)
            .on_click(cx.listener(|this, _, window, cx| {
                this.open_ioc_in_cubemx(None, window, cx);
            }));

        if self.cubemx_state.detected_ioc_files.len() <= 1 {
            return Some(
                div()
                    .flex_shrink_0()
                    .occlude()
                    .child(open_btn)
                    .into_any_element(),
            );
        }

        let choices = self.cubemx_state.detected_ioc_files.clone();
        let selected_key = active_ioc.map(FilePathKey::from_path);
        let view = cx.entity();
        let picker = Button::new("btn-toolbar-cubemx-pick")
            .ghost()
            .disabled(
                self.flash_panel.is_running()
                    || self.is_workflow_running()
                    || self.debug_panel.has_active_session(),
            )
            .xsmall()
            .compact()
            .h(px(ui::ICON_BTN_HEADER))
            .dropdown_caret(true)
            .tooltip(tr!("workbench.workflow.cubemx_select_ioc"))
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, _| {
                menu = ui::choice_menu(menu);
                menu = menu.item(PopupMenuItem::label(tr!(
                    "workbench.workflow.cubemx_select_ioc"
                )));
                for rel in &choices {
                    let v = view.clone();
                    let rel_clone = rel.clone();
                    let is_sel = Some(FilePathKey::from_path(rel)) == selected_key;
                    menu = menu.item(
                        PopupMenuItem::new(rel.display().to_string())
                            .checked(is_sel)
                            .on_click(move |_, _, cx| {
                                v.update(cx, |wb, cx| {
                                    wb.select_workspace_ioc(rel_clone.clone(), cx);
                                });
                            }),
                    );
                }
                menu
            });

        Some(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .occlude()
                .child(open_btn)
                .child(picker)
                .into_any_element(),
        )
    }

    #[inline(never)]
    pub(crate) fn render_sidebar_cubemx_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.cubemx_state.detected_ioc_files.is_empty() {
            return None;
        }
        let active_ioc = self.active_ioc_relative_path();
        let ioc_display = active_ioc
            .map(|ioc| ioc.display().to_string())
            .unwrap_or_else(|| tr!("workbench.workflow.cubemx_select_ioc").to_string());
        let cubemx_ready = self.resolved_cubemx_executable().is_some();
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;

        let action_label = if cubemx_ready {
            tr!("workbench.workflow.btn_open_cubemx")
        } else {
            tr!("workbench.workflow.btn_locate_cubemx")
        };

        let choices = self.cubemx_state.detected_ioc_files.clone();
        let multi_ioc = choices.len() > 1;
        let selected_key = active_ioc.map(FilePathKey::from_path);
        let view = cx.entity();

        let ioc_row = if multi_ioc {
            ui::select_button("btn-sidebar-cubemx-ioc-picker")
                .disabled(
                    self.flash_panel.is_running()
                        || self.is_workflow_running()
                        || self.debug_panel.has_active_session(),
                )
                .xsmall()
                .w_full()
                .label(ioc_display.clone())
                .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                    menu = ui::choice_menu(menu);
                    for rel in &choices {
                        let v = view.clone();
                        let rel_clone = rel.clone();
                        let is_sel = Some(FilePathKey::from_path(rel)) == selected_key;
                        menu = menu.item(
                            PopupMenuItem::new(rel.display().to_string())
                                .checked(is_sel)
                                .on_click(move |_, _, cx| {
                                    v.update(cx, |wb, cx| {
                                        wb.select_workspace_ioc(rel_clone.clone(), cx);
                                    });
                                }),
                        );
                    }
                    menu
                })
                .into_any_element()
        } else {
            div()
                .text_xs()
                .text_color(muted)
                .truncate()
                .child(ioc_display.clone())
                .into_any_element()
        };

        Some(
            v_flex()
                .id("cmake-sidebar-cubemx-card")
                .w_full()
                .p_2()
                .gap_1p5()
                .rounded_md()
                .border_1()
                .border_color(border)
                .bg(theme.group_box)
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1()
                                .min_w_0()
                                .child(PinaraIcon::FileMcu.sized(13.).text_color(theme.primary))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .truncate()
                                        .child(tr!("workbench.workflow.cubemx_card_title")),
                                ),
                        )
                        .when(self.cubemx_state.sync_in_flight, |row| {
                            row.child(Tag::info().xsmall().child(tr!("panels.cmake.configuring")))
                        }),
                )
                .child(ioc_row)
                .child(
                    Button::new("btn-sidebar-open-cubemx")
                        .small()
                        .w_full()
                        .when(cubemx_ready, |b| b.outline())
                        .when(!cubemx_ready, |b| b.ghost())
                        .icon(if cubemx_ready {
                            PinaraIcon::External
                        } else {
                            PinaraIcon::Settings
                        })
                        .label(action_label)
                        .disabled(active_ioc.is_none())
                        .loading(self.cubemx_state.launching)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_ioc_in_cubemx(None, window, cx);
                        })),
                )
                .when_some(self.cubemx_state.last_sync_notice.as_ref(), |card, note| {
                    card.child(div().text_xs().text_color(muted).child(note.clone()))
                })
                .into_any_element(),
        )
    }

    #[inline(never)]
    pub(crate) fn render_cubemx_settings_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let danger = theme.danger;
        let success = theme.success;
        let probe = &self.cubemx_state.probe;
        let resolved_exe = self.resolved_cubemx_executable();
        let has_manual = self
            .tools_settings
            .draft_config
            .configured_host_tool_path(HostToolKind::Stm32CubeMx)
            .is_some();
        let disabled = self.tools_settings.saving || !self.tools_settings.config_loaded;

        let status_el = if let Some(err) = &probe.error {
            div()
                .text_xs()
                .text_color(danger)
                .child(err.clone())
                .into_any_element()
        } else if let Some(resolved) = &resolved_exe {
            div()
                .text_xs()
                .text_color(success)
                .child(tr!(
                    "workbench.workflow.cubemx_settings_detected",
                    path = resolved.display()
                ))
                .into_any_element()
        } else {
            div()
                .text_xs()
                .text_color(muted)
                .child(tr!("workbench.workflow.cubemx_settings_not_detected"))
                .into_any_element()
        };

        v_flex()
            .id("tools-settings-cubemx-card")
            .w_full()
            .gap_1p5()
            .p_3()
            .rounded_md()
            .bg(theme.group_box)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(PinaraIcon::FileMcu.sized(14.).text_color(theme.primary))
                            .child(
                                div()
                                    .text_size(rems(13. / 16.))
                                    .text_color(theme.foreground)
                                    .child(tr!("workbench.workflow.cubemx_settings_title")),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .when(has_manual, |row| {
                                row.child(
                                    Button::new("btn-cubemx-auto")
                                        .ghost()
                                        .xsmall()
                                        .disabled(disabled)
                                        .label(tr!("workbench.workflow.cubemx_settings_auto"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.set_cubemx_configured_path(None, window, cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new("btn-cubemx-browse")
                                    .ghost()
                                    .small()
                                    .compact()
                                    .disabled(disabled)
                                    .icon(PinaraIcon::FolderOpen)
                                    .label(tr!("workbench.workflow.cubemx_settings_browse"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.browse_cubemx_executable(window, cx);
                                    })),
                            ),
                    ),
            )
            .child(
                Input::new(&self.cubemx_state.path_input)
                    .small()
                    .disabled(disabled),
            )
            .child(status_el)
            .into_any_element()
    }
}
