use std::path::PathBuf;

use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, App, Context, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Task, Window, div, px,
};
use pinara_core::{
    BuildActionKind, BuildProviderKind, BuildStatus, CmakeConfigurePreset, CmakeFileApiSnapshot,
    CmakePresetCatalog, CmakeTargetModel, CmakeToolchainVerification,
    DerivedCompileCommandsSnapshot, DeviceBackendKind, DeviceBackendPreference,
    DiscoveredProjectEntry, KeilBuildBackendMode, KeilCompilerKind, KeilOutputKind,
    LocalProjectConfig, MakefileProject, MinimalPresetPreview, PresetIssueSeverity, ProbeKind,
    ProjectConfig, UvprojxProject, UvprojxTarget, WorkspaceTrustState, builtin_target_chips, tr,
};
use pinara_engine::process::CancelToken;

use crate::app::{LocalToolchainField, OpenFolder, PinaraWorkbench};
use crate::icons::PinaraIcon;
use crate::motion;
use crate::panels::build_output::ResultsTab;
use crate::ui::{self, Tag};

/// State owned by `PinaraWorkbench` for multi-provider project configuration, CMake File API,
/// Keil `.uvprojx`, embedded `Makefile`, `.pinara/local.toml`, and derived `clangd` compilation DBs.
pub struct CmakeProjectState {
    pub trust_state: WorkspaceTrustState,
    /// Monotonic counter incremented whenever the user switches project entry, preset, target, or goal.
    pub selection_epoch: u64,

    pub inspect_epoch: u64,
    pub inspecting: bool,
    pub active_inspect_cancel: Option<CancelToken>,
    pub inspect_task: Task<()>,

    pub configure_epoch: u64,
    pub configuring: bool,
    pub active_configure_cancel: Option<CancelToken>,
    pub configure_task: Task<()>,

    pub explicit_entry_override: Option<DiscoveredProjectEntry>,
    pub discovered_entries: Vec<DiscoveredProjectEntry>,
    pub active_entry: Option<DiscoveredProjectEntry>,
    pub ambiguous_entries: bool,
    pub entry_selection_missing: bool,
    pub persist_project_config_after_inspect: bool,

    pub saved_project_config: ProjectConfig,
    pub project_config: ProjectConfig,
    pub project_config_existed: bool,
    pub project_config_dirty: bool,
    pub project_config_error: Option<String>,
    pub saving_project_config: bool,
    pub pending_project_config_save: bool,

    pub saved_local_config: LocalProjectConfig,
    pub local_config: LocalProjectConfig,
    pub local_config_existed: bool,
    pub local_config_dirty: bool,
    pub local_config_error: Option<String>,
    pub saving_local_config: bool,
    pub pending_resave_local_config: bool,
    pub pending_resave_recheck_cmake: bool,

    pub presets: Option<CmakePresetCatalog>,
    pub selected_preset: Option<String>,
    pub selected_target: Option<String>,
    pub effective_build_dir: Option<PathBuf>,
    pub preset_sync_epoch: u64,

    pub file_api: Option<CmakeFileApiSnapshot>,
    pub toolchain_verification: Option<CmakeToolchainVerification>,
    pub file_api_error: Option<String>,
    pub last_configure_error: Option<String>,
    pub last_notice: Option<String>,

    pub keil_project: Option<UvprojxProject>,
    pub keil_parse_error: Option<String>,
    pub selected_keil_target: Option<String>,

    pub makefile_project: Option<MakefileProject>,
    pub makefile_parse_error: Option<String>,
    pub selected_makefile_goal: Option<String>,

    pub derived_compile_db: Option<DerivedCompileCommandsSnapshot>,
    pub derived_db_error: Option<String>,
    pub derived_db_epoch: u64,
    pub generating_derived_db: bool,
    pub derived_db_task: Task<()>,

    pub detected_toolchain_files: Vec<PathBuf>,
    pub preset_draft_preview: Option<MinimalPresetPreview>,
    pub writing_presets: bool,
}

impl Default for CmakeProjectState {
    fn default() -> Self {
        Self::new()
    }
}

impl CmakeProjectState {
    pub fn new() -> Self {
        Self {
            trust_state: WorkspaceTrustState::Untrusted,
            selection_epoch: 0,
            inspect_epoch: 0,
            inspecting: false,
            active_inspect_cancel: None,
            inspect_task: Task::ready(()),
            configure_epoch: 0,
            configuring: false,
            active_configure_cancel: None,
            configure_task: Task::ready(()),
            explicit_entry_override: None,
            discovered_entries: Vec::new(),
            active_entry: None,
            ambiguous_entries: false,
            entry_selection_missing: false,
            persist_project_config_after_inspect: false,
            saved_project_config: ProjectConfig::default(),
            project_config: ProjectConfig::default(),
            project_config_existed: false,
            project_config_dirty: false,
            project_config_error: None,
            saving_project_config: false,
            pending_project_config_save: false,
            saved_local_config: LocalProjectConfig::default(),
            local_config: LocalProjectConfig::default(),
            local_config_existed: false,
            local_config_dirty: false,
            local_config_error: None,
            saving_local_config: false,
            pending_resave_local_config: false,
            pending_resave_recheck_cmake: false,
            presets: None,
            selected_preset: None,
            selected_target: None,
            effective_build_dir: None,
            preset_sync_epoch: 0,
            file_api: None,
            toolchain_verification: None,
            file_api_error: None,
            last_configure_error: None,
            last_notice: None,
            keil_project: None,
            keil_parse_error: None,
            selected_keil_target: None,
            makefile_project: None,
            makefile_parse_error: None,
            selected_makefile_goal: None,
            derived_compile_db: None,
            derived_db_error: None,
            derived_db_epoch: 0,
            generating_derived_db: false,
            derived_db_task: Task::ready(()),
            detected_toolchain_files: Vec::new(),
            preset_draft_preview: None,
            writing_presets: false,
        }
    }

    pub fn cancel_all(&mut self) {
        if let Some(cancel) = self.active_inspect_cancel.take() {
            cancel.cancel();
        }
        if let Some(cancel) = self.active_configure_cancel.take() {
            cancel.cancel();
        }
        self.inspect_task = Task::ready(());
        self.configure_task = Task::ready(());
        self.derived_db_task = Task::ready(());
        self.inspecting = false;
        self.configuring = false;
        self.generating_derived_db = false;
    }

    pub fn reset_for_workspace(&mut self) {
        self.cancel_all();
        self.selection_epoch = self.selection_epoch.saturating_add(1);
        self.inspect_epoch = self.inspect_epoch.saturating_add(1);
        self.configure_epoch = self.configure_epoch.saturating_add(1);
        self.derived_db_epoch = self.derived_db_epoch.saturating_add(1);
        self.trust_state = WorkspaceTrustState::Untrusted;
        self.explicit_entry_override = None;
        self.discovered_entries.clear();
        self.active_entry = None;
        self.ambiguous_entries = false;
        self.entry_selection_missing = false;
        self.persist_project_config_after_inspect = false;
        self.saved_project_config = ProjectConfig::default();
        self.project_config = ProjectConfig::default();
        self.project_config_existed = false;
        self.project_config_dirty = false;
        self.project_config_error = None;
        self.saving_project_config = false;
        self.pending_project_config_save = false;
        self.saved_local_config = LocalProjectConfig::default();
        self.local_config = LocalProjectConfig::default();
        self.local_config_existed = false;
        self.local_config_dirty = false;
        self.local_config_error = None;
        self.saving_local_config = false;
        self.pending_resave_local_config = false;
        self.pending_resave_recheck_cmake = false;
        self.presets = None;
        self.selected_preset = None;
        self.selected_target = None;
        self.effective_build_dir = None;
        self.preset_sync_epoch = self.preset_sync_epoch.saturating_add(1);
        self.file_api = None;
        self.toolchain_verification = None;
        self.file_api_error = None;
        self.last_configure_error = None;
        self.last_notice = None;
        self.keil_project = None;
        self.keil_parse_error = None;
        self.selected_keil_target = None;
        self.makefile_project = None;
        self.makefile_parse_error = None;
        self.selected_makefile_goal = None;
        self.derived_compile_db = None;
        self.derived_db_error = None;
        self.detected_toolchain_files.clear();
        self.preset_draft_preview = None;
        self.writing_presets = false;
    }

    pub fn recompute_dirty(&mut self) {
        self.project_config_dirty = self.project_config != self.saved_project_config;
        self.local_config_dirty = self.local_config != self.saved_local_config;
    }

    pub fn active_provider_kind(&self) -> Option<BuildProviderKind> {
        if self.ambiguous_entries || self.entry_selection_missing {
            return None;
        }
        if let Some(cfg_kind) = self.project_config.build.provider_kind() {
            return Some(cfg_kind);
        }
        self.active_entry.as_ref().map(|e| e.provider)
    }

    pub fn active_configure_preset(&self) -> Option<&CmakeConfigurePreset> {
        if self.ambiguous_entries || self.entry_selection_missing {
            return None;
        }
        let name = self.selected_preset.as_deref()?;
        self.presets.as_ref()?.find_configure_preset(name)
    }

    pub fn active_target_model(&self) -> Option<&CmakeTargetModel> {
        if self.ambiguous_entries || self.entry_selection_missing {
            return None;
        }
        let snapshot = self.file_api.as_ref()?;
        snapshot.resolve_selected_target(self.selected_target.as_deref())
    }

    pub fn resolve_target_selection(&self, snapshot: &CmakeFileApiSnapshot) -> Option<String> {
        snapshot
            .resolve_selected_target(self.selected_target.as_deref())
            .map(|target| target.name.clone())
            .or_else(|| self.selected_target.clone())
    }

    pub fn active_keil_target(&self) -> Option<&UvprojxTarget> {
        if self.ambiguous_entries || self.entry_selection_missing {
            return None;
        }
        let proj = self.keil_project.as_ref()?;
        match self.selected_keil_target.as_deref() {
            Some(name) => proj.find_target(name),
            None => proj.default_target(),
        }
    }

    pub fn active_keil_backend_mode(&self) -> KeilBuildBackendMode {
        self.project_config
            .build
            .keil_backend
            .unwrap_or(KeilBuildBackendMode::Uv4)
    }

    pub fn active_makefile_goal(&self) -> Option<&str> {
        if self.ambiguous_entries || self.entry_selection_missing {
            return None;
        }
        let proj = self.makefile_project.as_ref()?;
        match self.selected_makefile_goal.as_deref() {
            Some(goal) => proj
                .goals
                .iter()
                .find(|g| g.as_str() == goal)
                .map(String::as_str),
            None => Some(proj.default_goal()),
        }
    }

    pub fn toolbar_badge_label(&self) -> String {
        if self.configuring {
            return tr!("panels.cmake.configuring").to_string();
        }
        if self.ambiguous_entries {
            return tr!(
                "panels.cmake.status_ambiguous_entries",
                count = self.discovered_entries.len()
            );
        }
        match self.active_provider_kind() {
            Some(BuildProviderKind::KeilUvprojx) => {
                if let Some(t) = self.active_keil_target() {
                    format!("Keil · {} ({})", t.target_name, t.compiler.badge_label())
                } else {
                    "Keil".to_string()
                }
            }
            Some(BuildProviderKind::Makefile) => {
                if let Some(g) = self.active_makefile_goal() {
                    format!("Make · {g}")
                } else {
                    "Makefile".to_string()
                }
            }
            _ => match (
                self.selected_preset.as_deref(),
                self.active_target_model().map(|t| t.name.as_str()),
            ) {
                (Some(preset), Some(target)) => format!("{preset} / {target}"),
                (Some(preset), None) => preset.to_string(),
                _ => String::new(),
            },
        }
    }

    pub fn status_bar_summary(&self) -> String {
        if self.configuring {
            return tr!("panels.cmake.status_configuring").to_string();
        }
        if self.inspecting {
            return tr!("panels.cmake.status_scanning").to_string();
        }
        if self.ambiguous_entries {
            return tr!(
                "panels.cmake.status_ambiguous_entries",
                count = self.discovered_entries.len()
            );
        }
        match self.active_provider_kind() {
            Some(BuildProviderKind::KeilUvprojx) => {
                if let Some(t) = self.active_keil_target() {
                    tr!(
                        "panels.cmake.status_keil_target",
                        compiler = t.compiler.badge_label(),
                        target = &t.target_name
                    )
                } else {
                    "Keil: -".to_string()
                }
            }
            Some(BuildProviderKind::Makefile) => {
                let goal = self
                    .selected_makefile_goal
                    .as_deref()
                    .or_else(|| self.active_makefile_goal())
                    .unwrap_or_default();
                tr!("panels.cmake.status_makefile_goal", goal = goal)
            }
            _ => match (
                self.selected_preset.as_deref(),
                self.active_target_model().map(|t| t.name.as_str()),
            ) {
                (Some(preset), Some(target)) => {
                    tr!(
                        "panels.cmake.status_preset_target",
                        preset = preset,
                        target = target
                    )
                }
                (Some(preset), None) => {
                    tr!("panels.cmake.status_preset_no_api", preset = preset)
                }
                (None, _) => {
                    if self
                        .presets
                        .as_ref()
                        .is_some_and(|c| !c.has_project_presets && !c.has_user_presets)
                    {
                        tr!("panels.cmake.status_no_preset").to_string()
                    } else {
                        tr!("panels.cmake.status_unselected").to_string()
                    }
                }
            },
        }
    }
}

/// Dedicated standalone sidebar view for multi-provider project configuration & firmware builds.
#[inline(never)]
pub fn render_cmake_sidebar_view(
    wb: &PinaraWorkbench,
    _window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    if !wb.settings_ui.config.embedded_module_enabled {
        return ui::empty_state(
            tr!("panels.cmake.module_disabled_title"),
            tr!("panels.cmake.module_disabled_hint"),
            Button::new("cmake-open-modules")
                .primary()
                .small()
                .label(tr!("panels.cmake.btn_open_module_settings"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_settings_modal(
                        Some(crate::panels::settings::SettingsPage::Modules),
                        window,
                        cx,
                    );
                })),
            cx,
        );
    }

    let st = &wb.cmake_project;
    let has_workspace = wb.workspace_root_path().is_some();
    let primary_fg = cx.theme().primary;

    if !has_workspace {
        return render_empty_project_sidebar(primary_fg, cx);
    }

    let can_save_project = (!st.saving_project_config
        && (st.project_config_dirty || !st.project_config_existed))
        || (!st.saving_local_config && st.local_config_dirty);
    let any_dirty = st.project_config_dirty || st.local_config_dirty;
    let panel_title = match st.active_provider_kind() {
        Some(kind) => kind.display_name(),
        None => tr!("panels.cmake.title"),
    };

    let header = h_flex()
        .id("cmake-sidebar-header")
        .w_full()
        .h(px(32.))
        .pl_2p5()
        .pr_1p5()
        .gap_1()
        .items_center()
        .justify_between()
        .flex_shrink_0()
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_1p5()
                .items_center()
                .child(PinaraIcon::FileCmake.sized(14.).text_color(primary_fg))
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .truncate()
                        .child(panel_title),
                )
                .when(any_dirty, |row| {
                    row.child(Tag::info().xsmall().child(tr!("panels.cmake.tag_unsaved")))
                }),
        )
        .child(
            h_flex()
                .gap_0p5()
                .items_center()
                .flex_shrink_0()
                .child(
                    Button::new("btn-project-open-file")
                        .ghost()
                        .with_size(px(ui::ICON_BTN_TOOLBAR))
                        .icon(PinaraIcon::FolderOpen)
                        .tooltip(tr!("panels.cmake.tooltip_open_project_file"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.prompt_open_project_file(window, cx);
                        })),
                )
                .child(
                    Button::new("btn-cmake-save-project-cfg")
                        .ghost()
                        .with_size(px(ui::ICON_BTN_TOOLBAR))
                        .icon(PinaraIcon::Save)
                        .disabled(!can_save_project)
                        .tooltip(tr!("panels.cmake.tooltip_save_project_cfg"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            if this.cmake_project.local_config_dirty {
                                this.save_local_project_config(window, cx);
                            }
                            this.save_project_config(window, cx);
                        })),
                )
                .child(
                    Button::new("btn-cmake-open-build-output")
                        .ghost()
                        .with_size(px(ui::ICON_BTN_TOOLBAR))
                        .icon(PinaraIcon::PanelBottom)
                        .tooltip(tr!("panels.cmake.tooltip_open_build_output"))
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.open_results_tab(ResultsTab::Output, cx);
                        })),
                )
                .child(
                    Button::new("btn-cmake-refresh-readonly")
                        .ghost()
                        .with_size(px(ui::ICON_BTN_TOOLBAR))
                        .icon(PinaraIcon::Refresh)
                        .tooltip(tr!("panels.cmake.tooltip_refresh_presets"))
                        .disabled(st.inspecting)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.refresh_cmake_workspace_readonly(window, cx);
                        })),
                ),
        );

    let show_entry_picker = st.ambiguous_entries
        || st.entry_selection_missing
        || st.discovered_entries.len() > 1
        || st.active_entry.is_some();
    let provider_kind = st.active_provider_kind();

    let mut body = v_flex()
        .id("cmake-project-scroll-body")
        .w_full()
        .flex_1()
        .min_h_0()
        .overflow_y_scrollbar()
        .px_2p5()
        .pt_1()
        .pb_3()
        .gap_2();

    if show_entry_picker {
        body = body.child(render_entry_picker_row(wb, cx));
    }
    if let Some(card) = wb.render_sidebar_cubemx_card(cx) {
        body = body.child(card);
    }
    if st.ambiguous_entries {
        body = body.child(render_ambiguous_entry_banner(
            st.discovered_entries.len(),
            cx,
        ));
    } else {
        match provider_kind {
            Some(BuildProviderKind::KeilUvprojx) => {
                body = body.child(render_keil_controls_section(wb, cx));
            }
            Some(BuildProviderKind::Makefile) => {
                body = body.child(render_makefile_controls_section(wb, cx));
            }
            Some(BuildProviderKind::Cmake | BuildProviderKind::EspIdf) | None => {
                body = body
                    .child(render_preset_picker_row(wb, cx))
                    .child(render_target_picker_row(wb, cx))
                    .when(!wb.cmake_project.project_config.build.is_esp_idf(), |el| {
                        el.child(render_toolchain_profile_picker_row(wb, cx))
                    })
                    .child(render_cmake_actions_row(wb, cx));
            }
        }
    }

    body = body
        .when(!st.project_config.build.is_esp_idf(), |el| {
            el.child(render_chip_picker_row(wb, cx))
                .child(render_probe_summary_row(wb, cx))
        })
        .child(render_cmake_status_summary(wb, cx))
        .children(render_cmake_alerts(wb, cx))
        .when_some(
            wb.cmake_project.preset_draft_preview.as_ref(),
            |el, preview| {
                el.child(motion::enter_fade_slide(
                    "cmake-preset-draft-enter",
                    -6.,
                    160,
                    render_preset_draft_preview(wb, preview, cx),
                ))
            },
        );

    v_flex()
        .id("cmake-project-panel")
        .w_full()
        .flex_1()
        .min_h_0()
        .child(header)
        .child(body)
        .into_any_element()
}

#[inline(never)]
fn render_empty_project_sidebar(
    primary_fg: gpui_kit::Hsla,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let actions = v_flex()
        .gap_1p5()
        .items_center()
        .child(
            Button::new("cmake-empty-open-folder")
                .primary()
                .small()
                .icon(PinaraIcon::FolderOpen)
                .label(tr!("panels.cmake.btn_open_folder"))
                .tooltip(tr!("panels.cmake.tooltip_open_folder"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.on_open_folder(&OpenFolder, window, cx);
                })),
        )
        .child(
            Button::new("cmake-empty-open-project-file")
                .outline()
                .small()
                .icon(PinaraIcon::FileCmake)
                .label(tr!("panels.cmake.btn_open_project_file"))
                .tooltip(tr!("panels.cmake.tooltip_open_project_file"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.prompt_open_project_file(window, cx);
                })),
        );

    v_flex()
        .id("cmake-project-panel")
        .w_full()
        .flex_1()
        .min_h_0()
        .child(
            h_flex()
                .w_full()
                .h(px(32.))
                .pl_2p5()
                .pr_1p5()
                .gap_1()
                .items_center()
                .justify_between()
                .flex_shrink_0()
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(PinaraIcon::FileCmake.sized(14.).text_color(primary_fg))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .child(tr!("panels.cmake.title")),
                        ),
                ),
        )
        .child(ui::empty_state(
            tr!("panels.cmake.empty_no_folder_title"),
            tr!("panels.cmake.empty_no_folder_hint"),
            actions,
            cx,
        ))
        .into_any_element()
}

/// Labelled picker row: fixed-width caption + full-width dropdown trigger.
fn picker_row(label: &'static str, trigger: AnyElement, cx: &App) -> AnyElement {
    h_flex()
        .w_full()
        .gap_2()
        .items_center()
        .child(
            div()
                .w(px(52.))
                .flex_shrink_0()
                .text_size(px(12.))
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(div().flex_1().min_w_0().child(trigger))
        .into_any_element()
}

fn picker_trigger(id: &'static str, text: String, disabled: bool, cx: &App) -> Button {
    Button::new(id)
        .outline()
        .small()
        .w_full()
        .disabled(disabled)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap_1()
                .items_center()
                .justify_between()
                .child(div().min_w_0().truncate().text_size(px(12.)).child(text))
                .child(
                    PinaraIcon::ChevronsUpDown
                        .sized(13.)
                        .text_color(cx.theme().muted_foreground),
                ),
        )
}

#[inline(never)]
fn render_entry_picker_row(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let st = &wb.cmake_project;
    let entries = st.discovered_entries.clone();
    let active = st.active_entry.clone();
    let current_text = active
        .as_ref()
        .map(|e| e.display_label.clone())
        .or_else(|| {
            st.explicit_entry_override
                .as_ref()
                .map(|e| e.display_label.clone())
        })
        .or_else(|| st.project_config.build.project_file.clone())
        .unwrap_or_else(|| tr!("panels.cmake.select_entry_placeholder").to_string());
    let view = cx.entity();

    let trigger = picker_trigger("btn-project-entry-picker", current_text, st.inspecting, cx)
        .tooltip(tr!("panels.cmake.entry_tooltip"))
        .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
            for entry in &entries {
                let v = view.clone();
                let entry_click = entry.clone();
                let is_checked = active
                    .as_ref()
                    .is_some_and(|a| a.matches_entry(entry.provider, &entry.project_file));
                menu = menu.item(
                    PopupMenuItem::new(entry.display_label.clone())
                        .checked(is_checked)
                        .on_click(move |_, window, cx| {
                            v.update(cx, |this, cx| {
                                this.select_project_entry(entry_click.clone(), true, window, cx);
                            });
                        }),
                );
            }
            if !entries.is_empty() {
                menu = menu.separator();
            }
            let v_open = view.clone();
            menu.item(
                PopupMenuItem::new(tr!("panels.cmake.btn_open_project_file")).on_click(
                    move |_, window, cx| {
                        v_open.update(cx, |this, cx| {
                            this.prompt_open_project_file(window, cx);
                        });
                    },
                ),
            )
        });

    picker_row(
        tr!("panels.cmake.label_entry"),
        trigger.into_any_element(),
        cx,
    )
}

#[inline(never)]
fn render_ambiguous_entry_banner(count: usize, cx: &App) -> AnyElement {
    let warning = cx.theme().warning;
    div()
        .w_full()
        .p_2()
        .text_xs()
        .text_color(warning)
        .bg(warning.opacity(0.10))
        .border_1()
        .border_color(warning)
        .rounded_sm()
        .child(tr!("panels.cmake.ambiguous_entries_banner", count = count))
        .into_any_element()
}

#[inline(never)]
fn render_keil_controls_section(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let st = &wb.cmake_project;
    let lib_suffix = tr!("panels.cmake.keil_target_lib_suffix");
    let targets: Vec<(String, String)> = st
        .keil_project
        .as_ref()
        .map(|proj| {
            proj.targets
                .iter()
                .map(|t| {
                    let kind_tag = if t.output_kind == KeilOutputKind::StaticLibrary {
                        lib_suffix
                    } else {
                        ""
                    };
                    let label = format!(
                        "{} ({} · {}){kind_tag}",
                        t.target_name,
                        t.compiler.badge_label(),
                        t.device
                    );
                    (t.target_name.clone(), label)
                })
                .collect()
        })
        .unwrap_or_default();

    let active_target = st.active_keil_target();
    let active_name = active_target.map(|t| t.target_name.clone());
    let current_label = active_target
        .map(|t| {
            let kind_tag = if t.output_kind == KeilOutputKind::StaticLibrary {
                lib_suffix
            } else {
                ""
            };
            format!("{} ({}){kind_tag}", t.target_name, t.compiler.badge_label())
        })
        .or_else(|| st.selected_keil_target.clone())
        .unwrap_or_else(|| tr!("panels.cmake.keil_select_target").to_string());
    let target_tooltip = active_target
        .map(|t| {
            tr!(
                "panels.cmake.keil_target_tooltip",
                device = &t.device,
                compiler = t.compiler.badge_label(),
                artifact = t.artifact_path_from_uvprojx.display()
            )
        })
        .unwrap_or_else(|| tr!("panels.cmake.keil_select_target").to_string());

    let view_tgt = cx.entity();
    let target_trigger = picker_trigger(
        "btn-keil-target-picker",
        current_label,
        targets.is_empty(),
        cx,
    )
    .tooltip(target_tooltip)
    .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
        for (name, label) in &targets {
            let v = view_tgt.clone();
            let click_name = name.clone();
            menu = menu.item(
                PopupMenuItem::new(label.clone())
                    .checked(active_name.as_deref() == Some(name.as_str()))
                    .on_click(move |_, window, cx| {
                        v.update(cx, |this, cx| {
                            this.select_keil_target(click_name.clone(), window, cx);
                        });
                    }),
            );
        }
        menu
    });

    let backend = st.active_keil_backend_mode();
    let view_be = cx.entity();
    let backend_trigger = picker_trigger(
        "btn-keil-backend-picker",
        backend.label().to_string(),
        false,
        cx,
    )
    .tooltip(tr!("panels.cmake.keil_backend_tooltip"))
    .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
        let v_uv4 = view_be.clone();
        let v_ninja = view_be.clone();
        menu.item(
            PopupMenuItem::new(KeilBuildBackendMode::Uv4.label())
                .checked(backend == KeilBuildBackendMode::Uv4)
                .on_click(move |_, _, cx| {
                    v_uv4.update(cx, |this, cx| {
                        this.set_keil_backend_mode(KeilBuildBackendMode::Uv4, cx);
                    });
                }),
        )
        .item(
            PopupMenuItem::new(KeilBuildBackendMode::DerivedNinja.label())
                .checked(backend == KeilBuildBackendMode::DerivedNinja)
                .on_click(move |_, _, cx| {
                    v_ninja.update(cx, |this, cx| {
                        this.set_keil_backend_mode(KeilBuildBackendMode::DerivedNinja, cx);
                    });
                }),
        )
    });

    let is_static_lib =
        active_target.is_some_and(|t| t.output_kind == KeilOutputKind::StaticLibrary);
    let show_parallel = backend == KeilBuildBackendMode::DerivedNinja;

    v_flex()
        .w_full()
        .gap_2()
        .child(picker_row(
            tr!("panels.cmake.label_target"),
            target_trigger.into_any_element(),
            cx,
        ))
        .child(render_toolchain_profile_picker_row(wb, cx))
        .child(picker_row(
            tr!("panels.cmake.label_backend"),
            backend_trigger.into_any_element(),
            cx,
        ))
        .when(is_static_lib, |col| {
            let warn = cx.theme().warning;
            col.child(
                div()
                    .w_full()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(warn)
                    .bg(warn.opacity(0.10))
                    .border_1()
                    .border_color(warn)
                    .rounded_sm()
                    .child(tr!("panels.cmake.keil_static_lib_notice")),
            )
        })
        .child(render_non_cmake_build_actions_row(wb, show_parallel, cx))
        .child(render_keil_local_paths_card(wb, cx))
        .into_any_element()
}

#[inline(never)]
fn render_makefile_controls_section(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let st = &wb.cmake_project;
    let goals: Vec<String> = st
        .makefile_project
        .as_ref()
        .map(|p| p.goals.clone())
        .unwrap_or_default();
    let active_goal = st
        .selected_makefile_goal
        .as_deref()
        .or_else(|| st.active_makefile_goal())
        .unwrap_or_default()
        .to_string();
    let tooltip = st
        .makefile_project
        .as_ref()
        .map(|p| {
            tr!(
                "panels.cmake.makefile_goal_tooltip",
                build_dir = p.build_dir_from_makefile.display()
            )
        })
        .unwrap_or_default();
    let is_non_elf_goal = st
        .makefile_project
        .as_ref()
        .is_some_and(|p| !p.goal_produces_elf(&active_goal));
    let view = cx.entity();
    let checked_goal = active_goal.clone();
    let goal_trigger = picker_trigger("btn-makefile-goal-picker", active_goal.clone(), false, cx)
        .tooltip(tooltip)
        .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
            for g in &goals {
                let v = view.clone();
                let click_goal = g.clone();
                menu = menu.item(
                    PopupMenuItem::new(g.clone())
                        .checked(checked_goal == *g)
                        .on_click(move |_, window, cx| {
                            v.update(cx, |this, cx| {
                                this.select_makefile_goal(click_goal.clone(), window, cx);
                            });
                        }),
                );
            }
            menu
        });

    v_flex()
        .w_full()
        .gap_2()
        .child(picker_row(
            tr!("panels.cmake.label_goal"),
            goal_trigger.into_any_element(),
            cx,
        ))
        .child(render_toolchain_profile_picker_row(wb, cx))
        .when(is_non_elf_goal, |col| {
            let warn = cx.theme().warning;
            col.child(
                div()
                    .w_full()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(warn)
                    .bg(warn.opacity(0.10))
                    .border_1()
                    .border_color(warn)
                    .rounded_sm()
                    .child(tr!(
                        "panels.cmake.makefile_non_elf_goal_notice",
                        goal = &active_goal
                    )),
            )
        })
        .child(render_non_cmake_build_actions_row(wb, true, cx))
        .child(render_makefile_local_paths_card(wb, cx))
        .into_any_element()
}

#[inline(never)]
fn render_non_cmake_build_actions_row(
    wb: &PinaraWorkbench,
    show_parallel_jobs: bool,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let st = &wb.cmake_project;
    let bp = &wb.build_panel;
    let is_building = bp.running || bp.pending_build_after_save.is_some();
    let workflow_busy = wb.is_workflow_running();
    let preflight = wb.active_provider_build_preflight();
    let can_run = preflight.is_ok() && !is_building && !workflow_busy;
    let trusted = st.trust_state.is_trusted();
    let disabled_tooltip = preflight
        .err()
        .unwrap_or_else(|| tr!("panels.cmake.tooltip_build").to_string());

    v_flex()
        .w_full()
        .gap_1p5()
        .child(
            h_flex()
                .w_full()
                .gap_1p5()
                .items_center()
                .child(if is_building {
                    Button::new("btn-provider-cancel-build")
                        .danger()
                        .small()
                        .flex_1()
                        .icon(PinaraIcon::Stop)
                        .label(tr!("panels.cmake.btn_stop"))
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.cancel_build(cx);
                        }))
                } else {
                    Button::new("btn-provider-build-now")
                        .primary()
                        .small()
                        .flex_1()
                        .icon(PinaraIcon::Build)
                        .disabled(!can_run)
                        .label(tr!("panels.cmake.btn_build"))
                        .tooltip(if can_run && trusted {
                            tr!("panels.cmake.tooltip_build").to_string()
                        } else {
                            disabled_tooltip.clone()
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            if this.cmake_project.trust_state.is_trusted() {
                                this.trigger_build(BuildActionKind::Build, window, cx);
                            } else {
                                this.trust_and_run_build(BuildActionKind::Build, window, cx);
                            }
                        }))
                })
                .child(
                    Button::new("btn-provider-rebuild-now")
                        .outline()
                        .small()
                        .flex_1()
                        .icon(PinaraIcon::Rebuild)
                        .disabled(!can_run || is_building)
                        .label(tr!("panels.cmake.btn_rebuild"))
                        .tooltip(if can_run && trusted {
                            tr!("panels.cmake.tooltip_rebuild").to_string()
                        } else {
                            disabled_tooltip
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            if this.cmake_project.trust_state.is_trusted() {
                                this.trigger_build(BuildActionKind::RebuildCleanFirst, window, cx);
                            } else {
                                this.trust_and_run_build(
                                    BuildActionKind::RebuildCleanFirst,
                                    window,
                                    cx,
                                );
                            }
                        })),
                ),
        )
        .when(show_parallel_jobs, |col| {
            col.child(h_flex().w_full().justify_end().child(
                crate::panels::build_output::render_parallel_jobs_button(
                    "btn-provider-parallel-jobs",
                    Anchor::BottomRight,
                    bp,
                    cx,
                ),
            ))
        })
        .into_any_element()
}

#[inline(never)]
fn render_keil_local_paths_card(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let st = &wb.cmake_project;
    let border_color = cx.theme().sidebar_border;
    let muted_fg = cx.theme().muted_foreground;
    let resolved = wb.resolved_provider_toolchains();
    let active_target = st.active_keil_target();
    let is_ac5 = active_target.is_some_and(|t| t.compiler == KeilCompilerKind::Ac5);
    let is_ninja_mode = st.active_keil_backend_mode() == KeilBuildBackendMode::DerivedNinja;

    let mut card = v_flex()
        .w_full()
        .p_2()
        .gap_1p5()
        .rounded(px(6.))
        .border_1()
        .border_color(border_color)
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(muted_fg)
                        .child(tr!("panels.cmake.local_paths_header")),
                )
                .when(st.local_config_dirty, |row| {
                    row.child(
                        Button::new("btn-save-keil-local-toml")
                            .primary()
                            .xsmall()
                            .disabled(st.saving_local_config)
                            .label(tr!("panels.cmake.local_paths_save_btn"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save_local_project_config(window, cx);
                            })),
                    )
                }),
        )
        .child(render_local_tool_path_row(
            "local-path-uv4",
            tr!("panels.cmake.local_label_uv4"),
            LocalToolchainField::Uv4Executable,
            st.local_config.toolchains.uv4_executable.as_ref(),
            resolved.uv4_executable.as_ref(),
            cx,
        ));

    if is_ac5 {
        card = card.child(render_local_tool_path_row(
            "local-path-armcc",
            tr!("panels.cmake.local_label_armcc"),
            LocalToolchainField::ArmccExecutable,
            st.local_config.toolchains.armcc_executable.as_ref(),
            resolved.armcc_executable.as_ref(),
            cx,
        ));
    } else {
        card = card.child(render_local_tool_path_row(
            "local-path-armclang",
            tr!("panels.cmake.local_label_armclang"),
            LocalToolchainField::ArmclangExecutable,
            st.local_config.toolchains.armclang_executable.as_ref(),
            resolved.armclang_executable.as_ref(),
            cx,
        ));
    }

    if is_ninja_mode {
        card = card
            .child(render_local_tool_path_row(
                "local-path-armlink",
                tr!("panels.cmake.local_label_armlink"),
                LocalToolchainField::ArmlinkExecutable,
                st.local_config.toolchains.armlink_executable.as_ref(),
                resolved.armlink_executable.as_ref(),
                cx,
            ))
            .child(render_local_tool_path_row(
                "local-path-ninja",
                tr!("panels.cmake.local_label_ninja"),
                LocalToolchainField::NinjaExecutable,
                st.local_config.toolchains.ninja_executable.as_ref(),
                resolved.ninja_executable.as_ref(),
                cx,
            ));
    }

    card.child(render_local_tool_path_row(
        "local-path-pack-root",
        tr!("panels.cmake.local_label_pack_root"),
        LocalToolchainField::CmsisPackRoot,
        st.local_config.toolchains.cmsis_pack_root.as_ref(),
        resolved.cmsis_pack_root.as_ref(),
        cx,
    ))
    .into_any_element()
}

#[inline(never)]
fn render_makefile_local_paths_card(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let st = &wb.cmake_project;
    let border_color = cx.theme().sidebar_border;
    let muted_fg = cx.theme().muted_foreground;
    let resolved = wb.resolved_provider_toolchains();

    v_flex()
        .w_full()
        .p_2()
        .gap_1p5()
        .rounded(px(6.))
        .border_1()
        .border_color(border_color)
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(muted_fg)
                        .child(tr!("panels.cmake.local_paths_header")),
                )
                .when(st.local_config_dirty, |row| {
                    row.child(
                        Button::new("btn-save-make-local-toml")
                            .primary()
                            .xsmall()
                            .disabled(st.saving_local_config)
                            .label(tr!("panels.cmake.local_paths_save_btn"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save_local_project_config(window, cx);
                            })),
                    )
                }),
        )
        .child(render_local_tool_path_row(
            "local-path-gnu-make",
            tr!("panels.cmake.local_label_gnu_make"),
            LocalToolchainField::GnuMakeExecutable,
            st.local_config.toolchains.gnu_make_executable.as_ref(),
            resolved.gnu_make_executable.as_ref(),
            cx,
        ))
        .child(render_local_tool_path_row(
            "local-path-arm-gcc",
            tr!("panels.cmake.local_label_arm_gcc"),
            LocalToolchainField::ArmGccExecutable,
            st.local_config.toolchains.arm_gcc_executable.as_ref(),
            resolved.arm_gcc_executable.as_ref(),
            cx,
        ))
        .into_any_element()
}

#[inline(never)]
fn render_local_tool_path_row(
    id_prefix: &'static str,
    label: &'static str,
    field: LocalToolchainField,
    explicit_value: Option<&PathBuf>,
    auto_fallback: Option<&PathBuf>,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let muted_fg = cx.theme().muted_foreground;
    let display_text = if let Some(explicit) = explicit_value {
        explicit.display().to_string()
    } else if let Some(auto_path) = auto_fallback {
        tr!(
            "panels.cmake.local_paths_fallback_auto",
            path = auto_path.display()
        )
    } else {
        tr!("panels.cmake.local_paths_not_set").to_string()
    };

    v_flex()
        .w_full()
        .gap_0p5()
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_1()
                .child(div().text_size(px(11.)).text_color(muted_fg).child(label))
                .child(
                    h_flex()
                        .gap_0p5()
                        .items_center()
                        .child(
                            Button::new((id_prefix, 1usize))
                                .outline()
                                .xsmall()
                                .label(tr!("panels.cmake.local_paths_pick_btn"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.prompt_pick_local_toolchain_path(field, window, cx);
                                })),
                        )
                        .when(explicit_value.is_some(), |row| {
                            row.child(
                                Button::new((id_prefix, 2usize))
                                    .ghost()
                                    .xsmall()
                                    .label(tr!("panels.cmake.local_paths_clear_btn"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.set_local_toolchain_path(
                                            field, None, true, window, cx,
                                        );
                                    })),
                            )
                        }),
                ),
        )
        .child(
            div()
                .w_full()
                .text_size(px(11.))
                .text_color(if explicit_value.is_some() {
                    cx.theme().foreground
                } else {
                    muted_fg
                })
                .truncate()
                .child(display_text),
        )
        .into_any_element()
}

#[inline(never)]
fn render_preset_picker_row(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let st = &wb.cmake_project;
    if st.project_config.build.is_esp_idf() {
        return picker_row(
            tr!("panels.cmake.build_provider"),
            div()
                .child(
                    wb.tools_settings
                        .esp_idf
                        .sdk
                        .as_ref()
                        .map(|s| s.label.clone())
                        .unwrap_or_else(|| "ESP-IDF".into()),
                )
                .into_any_element(),
            cx,
        );
    }
    let has_workspace = wb.workspace_root_path().is_some();
    let visible: Vec<(String, String, bool)> = st
        .presets
        .as_ref()
        .map(|c| {
            c.visible_configure_presets()
                .into_iter()
                .map(|p| {
                    (
                        p.name.clone(),
                        p.effective_label().to_string(),
                        p.is_selectable(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let current = st
        .active_configure_preset()
        .map(|p| p.effective_label().to_string())
        .or_else(|| st.selected_preset.clone())
        .unwrap_or_else(|| {
            if st.inspecting {
                tr!("panels.cmake.scanning").to_string()
            } else if visible.is_empty() {
                tr!("panels.cmake.no_preset").to_string()
            } else {
                tr!("panels.cmake.select_preset").to_string()
            }
        });
    let selected = st.selected_preset.clone();
    let configuring = st.configuring;
    let can_add = has_workspace && !st.writing_presets;
    let view = cx.entity();

    let trigger = picker_trigger(
        "btn-cmake-preset-picker",
        current,
        !has_workspace || configuring,
        cx,
    )
    .tooltip(
        st.active_configure_preset()
            .map(|p| {
                let generator = p
                    .generator
                    .as_deref()
                    .unwrap_or_else(|| tr!("panels.cmake.unspecified"));
                let build_dir = p
                    .binary_dir
                    .as_ref()
                    .map(|d| d.display().to_string())
                    .unwrap_or_else(|| tr!("panels.cmake.undefined").to_string());
                tr!(
                    "panels.cmake.preset_tooltip",
                    generator = generator,
                    build_dir = build_dir
                )
            })
            .unwrap_or_else(|| "CMake configurePreset".to_string()),
    )
    .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
        for (name, label, selectable) in &visible {
            let v = view.clone();
            let name_click = name.clone();
            menu = menu.item(
                PopupMenuItem::new(label.clone())
                    .checked(selected.as_deref() == Some(name.as_str()))
                    .disabled(!*selectable)
                    .on_click(move |_, window, cx| {
                        v.update(cx, |this, cx| {
                            this.select_cmake_preset(name_click.clone(), window, cx);
                        });
                    }),
            );
        }
        if !visible.is_empty() {
            menu = menu.separator();
        }
        let v_debug = view.clone();
        let v_release = view.clone();
        menu.item(
            PopupMenuItem::new(tr!("panels.cmake.add_debug_preset"))
                .disabled(!can_add)
                .on_click(move |_, _, cx| {
                    v_debug.update(cx, |this, cx| {
                        this.preview_minimal_cmake_presets("Debug", "Debug", cx);
                    });
                }),
        )
        .item(
            PopupMenuItem::new(tr!("panels.cmake.add_release_preset"))
                .disabled(!can_add)
                .on_click(move |_, _, cx| {
                    v_release.update(cx, |this, cx| {
                        this.preview_minimal_cmake_presets("Release", "Release", cx);
                    });
                }),
        )
    });

    picker_row(
        tr!("panels.cmake.label_preset"),
        trigger.into_any_element(),
        cx,
    )
}

#[inline(never)]
fn render_target_picker_row(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let st = &wb.cmake_project;
    let targets: Vec<String> = st
        .file_api
        .as_ref()
        .map(|s| {
            s.executable_targets()
                .into_iter()
                .map(|t| t.name.clone())
                .collect()
        })
        .unwrap_or_default();
    let active = st.active_target_model();
    let active_name = active.map(|t| t.name.clone());
    let current = active_name
        .clone()
        .or_else(|| st.selected_target.clone())
        .unwrap_or_else(|| {
            if st.file_api.is_none() {
                tr!("panels.cmake.target_after_configure").to_string()
            } else {
                tr!("panels.cmake.no_executable_targets").to_string()
            }
        });
    let tooltip = active
        .and_then(|t| t.primary_artifact.as_ref())
        .map(|a| {
            tr!(
                "panels.cmake.target_artifact_tooltip",
                path = a.full_path.display()
            )
        })
        .unwrap_or_else(|| tr!("panels.cmake.target_default_tooltip").to_string());
    let view = cx.entity();

    let trigger = picker_trigger("btn-cmake-target-picker", current, targets.is_empty(), cx)
        .tooltip(tooltip)
        .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
            for name in &targets {
                let v = view.clone();
                let name_click = name.clone();
                menu = menu.item(
                    PopupMenuItem::new(name.clone())
                        .checked(active_name.as_deref() == Some(name.as_str()))
                        .on_click(move |_, window, cx| {
                            v.update(cx, |this, cx| {
                                this.select_cmake_target(name_click.clone(), window, cx);
                            });
                        }),
                );
            }
            menu
        });

    picker_row(
        tr!("panels.cmake.label_target"),
        trigger.into_any_element(),
        cx,
    )
}

#[inline(never)]
fn render_chip_picker_row(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let has_workspace = wb.workspace_root_path().is_some();
    let active_chip = wb.active_target_chip();
    let selected_id = active_chip.as_ref().map(|c| c.chip_id.clone());
    let current = active_chip
        .as_ref()
        .map(|c| c.display_name.clone())
        .or_else(|| wb.flash_profile_id().map(str::to_owned))
        .unwrap_or_else(|| tr!("panels.cmake.chip_unselected").to_string());
    let probe_kind = wb
        .active_probe_selector()
        .map(|p| p.probe_kind)
        .unwrap_or(ProbeKind::StLink);
    let backend_for_badge = match wb.effective_backend_preference() {
        DeviceBackendPreference::Auto | DeviceBackendPreference::OpenOcd => {
            DeviceBackendKind::OpenOcd
        }
        DeviceBackendPreference::CubeProgrammerCli => DeviceBackendKind::CubeProgrammerCli,
        DeviceBackendPreference::PyOcdPack => DeviceBackendKind::PyOcdPack,
    };
    let view = cx.entity();
    let epoch = wb.workspace_epoch;

    let trigger = picker_trigger(
        "btn-cmake-chip-picker",
        current,
        !has_workspace || wb.cmake_project.inspecting,
        cx,
    )
    .tooltip(tr!("panels.cmake.chip_tooltip"))
    .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
        for chip in builtin_target_chips() {
            let v = view.clone();
            let cid = chip.chip_id.clone();
            let tier = chip.support_tier_for(probe_kind, backend_for_badge);
            menu = menu.item(
                PopupMenuItem::new(format!("{} · {}", chip.display_name, tier.label()))
                    .checked(selected_id.as_deref() == Some(cid.as_str()))
                    .on_click(move |_, _, cx| {
                        let chosen = cid.clone();
                        v.update(cx, |this, cx| {
                            if this.workspace_epoch == epoch {
                                this.select_project_target_chip(chosen, cx);
                            }
                        });
                    }),
            );
        }
        menu
    });

    picker_row(
        tr!("panels.cmake.label_chip"),
        trigger.into_any_element(),
        cx,
    )
}

#[inline(never)]
fn render_probe_summary_row(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let has_workspace = wb.workspace_root_path().is_some();
    let summary = wb.cmake_panel_probe_summary();
    let trigger = Button::new("btn-cmake-probe-summary")
        .outline()
        .small()
        .w_full()
        .disabled(!has_workspace)
        .tooltip(tr!("panels.cmake.probe_tooltip"))
        .on_click(cx.listener(|this, _, _window, cx| {
            this.open_results_tab(ResultsTab::Flash, cx);
        }))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap_1()
                .items_center()
                .justify_between()
                .child(div().min_w_0().truncate().text_size(px(12.)).child(summary))
                .child(
                    PinaraIcon::External
                        .sized(12.)
                        .text_color(cx.theme().muted_foreground),
                ),
        );

    picker_row(
        tr!("panels.cmake.label_probe"),
        trigger.into_any_element(),
        cx,
    )
}

#[inline(never)]
fn render_toolchain_profile_picker_row(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let st = &wb.cmake_project;
    let has_workspace = wb.workspace_root_path().is_some();
    let active_target = wb.active_toolchain_target_name();
    let selection = wb.active_target_toolchain_selection();
    let family_profiles = wb.discovered_compiler_profiles(Some(selection.requirement.family));

    let current_label = match &selection.resolved_profile {
        Some(prof) if selection.selection_source.is_explicit_pin() => tr!(
            "panels.cmake.toolchain_pinned_label",
            id = &prof.profile_id,
            ver = &prof.detected_version
        ),
        Some(prof) => tr!(
            "panels.cmake.toolchain_auto_label",
            summary = prof.summary_label()
        ),
        None => match &selection.local_requested_profile_id {
            Some(missing_id) => tr!(
                "panels.cmake.toolchain_pinned_missing_label",
                id = missing_id
            ),
            None => tr!("panels.cmake.toolchain_none_detected").to_string(),
        },
    };

    let local_pinned_id = st
        .local_config
        .profile_for_target(active_target.as_deref())
        .map(|(id, _)| id.to_string());
    let view = cx.entity();

    let trigger = picker_trigger(
        "btn-cmake-toolchain-picker",
        current_label,
        !has_workspace || st.configuring,
        cx,
    )
    .tooltip(tr!("panels.cmake.toolchain_picker_tooltip"))
    .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
        let v_auto = view.clone();
        let target_for_auto = active_target.clone();
        menu = menu.item(
            PopupMenuItem::new(tr!("panels.cmake.toolchain_menu_auto"))
                .checked(local_pinned_id.is_none())
                .on_click(move |_, window, cx| {
                    v_auto.update(cx, |this, cx| {
                        this.select_target_local_toolchain_profile(
                            target_for_auto.clone(),
                            None,
                            window,
                            cx,
                        );
                    });
                }),
        );
        if !family_profiles.is_empty() {
            menu = menu.separator();
        }
        for prof in &family_profiles {
            let v = view.clone();
            let pid = prof.profile_id.clone();
            let target_for_click = active_target.clone();
            let is_checked = local_pinned_id
                .as_deref()
                .is_some_and(|cur| cur.eq_ignore_ascii_case(&pid));
            let label = format!("{} (v{})", prof.profile_id, prof.detected_version);
            menu = menu.item(PopupMenuItem::new(label).checked(is_checked).on_click(
                move |_, window, cx| {
                    v.update(cx, |this, cx| {
                        this.select_target_local_toolchain_profile(
                            target_for_click.clone(),
                            Some(pid.clone()),
                            window,
                            cx,
                        );
                    });
                },
            ));
        }
        menu = menu.separator();
        let v_settings = view.clone();
        menu.item(
            PopupMenuItem::new(tr!("panels.cmake.toolchain_menu_open_settings")).on_click(
                move |_, window, cx| {
                    v_settings.update(cx, |this, cx| {
                        this.open_tool_settings(window, cx);
                    });
                },
            ),
        )
    });

    picker_row(
        tr!("panels.cmake.label_toolchain"),
        trigger.into_any_element(),
        cx,
    )
}

#[inline(never)]
fn render_cmake_actions_row(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let st = &wb.cmake_project;
    let bp = &wb.build_panel;
    let has_workspace = wb.workspace_root_path().is_some();
    let frontend = wb.build_frontend();
    let active_preset_ready = st
        .active_configure_preset()
        .is_some_and(|p| p.is_selectable() && p.binary_dir.is_some());
    let is_building = bp.running || bp.pending_build_after_save.is_some();
    let can_run = has_workspace
        && frontend.is_ok()
        && active_preset_ready
        && !st.configuring
        && !is_building
        && !wb.is_workflow_running();
    let trusted = st.trust_state.is_trusted();
    let run_tooltip = frontend
        .err()
        .unwrap_or(tr!("panels.cmake.tooltip_trust_and_run"));

    v_flex()
        .w_full()
        .gap_1p5()
        .child(
            h_flex()
                .w_full()
                .gap_1p5()
                .items_center()
                .child(if st.configuring {
                    Button::new("btn-cmake-cancel-configure")
                        .danger()
                        .small()
                        .flex_1()
                        .label(tr!("panels.cmake.btn_cancel_configure"))
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.cancel_cmake_configure(cx);
                        }))
                } else {
                    Button::new("btn-cmake-configure-file-api")
                        .outline()
                        .small()
                        .flex_1()
                        .disabled(!can_run)
                        .label(if trusted {
                            tr!("panels.cmake.btn_configure")
                        } else {
                            tr!("panels.cmake.btn_trust_configure")
                        })
                        .tooltip(run_tooltip)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.trust_and_configure_cmake(window, cx);
                        }))
                })
                .child(if is_building {
                    Button::new("btn-cmake-cancel-build")
                        .danger()
                        .small()
                        .flex_1()
                        .icon(PinaraIcon::Stop)
                        .label(tr!("panels.cmake.btn_stop"))
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.cancel_build(cx);
                        }))
                } else {
                    Button::new("btn-cmake-build-now")
                        .primary()
                        .small()
                        .flex_1()
                        .icon(PinaraIcon::Build)
                        .disabled(!can_run)
                        .label(tr!("panels.cmake.btn_build"))
                        .tooltip(if trusted {
                            tr!("panels.cmake.tooltip_build")
                        } else {
                            run_tooltip
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            if this.cmake_project.trust_state.is_trusted() {
                                this.trigger_build(BuildActionKind::Build, window, cx);
                            } else {
                                this.trust_and_run_build(BuildActionKind::Build, window, cx);
                            }
                        }))
                }),
        )
        .child(
            h_flex()
                .w_full()
                .gap_1p5()
                .items_center()
                .child(
                    Button::new("btn-cmake-rebuild-now")
                        .outline()
                        .small()
                        .flex_1()
                        .icon(PinaraIcon::Rebuild)
                        .disabled(!can_run)
                        .label(tr!("panels.cmake.btn_rebuild"))
                        .tooltip(if trusted {
                            tr!("panels.cmake.tooltip_rebuild")
                        } else {
                            run_tooltip
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            if this.cmake_project.trust_state.is_trusted() {
                                this.trigger_build(BuildActionKind::RebuildCleanFirst, window, cx);
                            } else {
                                this.trust_and_run_build(
                                    BuildActionKind::RebuildCleanFirst,
                                    window,
                                    cx,
                                );
                            }
                        })),
                )
                .when(!st.project_config.build.is_esp_idf(), |row| {
                    row.child(crate::panels::build_output::render_parallel_jobs_button(
                        "btn-cmake-parallel-jobs",
                        Anchor::BottomRight,
                        bp,
                        cx,
                    ))
                }),
        )
        .into_any_element()
}

#[inline(never)]
fn render_cmake_status_summary(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let border_color = theme.sidebar_border;
    let muted_fg = theme.muted_foreground;
    let info = theme.info;
    let success = theme.success;
    let warning = theme.warning;
    let danger = theme.danger;

    let st = &wb.cmake_project;
    let bp = &wb.build_panel;

    let status_pill = match bp.current_status() {
        BuildStatus::Idle => ui::status_pill(
            tr!("panels.cmake.pill_idle"),
            muted_fg.opacity(0.6),
            muted_fg.opacity(0.11),
            muted_fg,
        ),
        BuildStatus::Running { stage } => ui::status_pill(
            tr!("panels.cmake.pill_running", stage = stage.label()),
            info,
            info.opacity(0.14),
            info,
        ),
        BuildStatus::Succeeded => ui::status_pill(
            tr!("panels.cmake.pill_succeeded"),
            success,
            success.opacity(0.14),
            success,
        ),
        BuildStatus::SucceededWithWarnings => ui::status_pill(
            tr!("panels.cmake.pill_succeeded_warnings"),
            warning,
            warning.opacity(0.14),
            warning,
        ),
        BuildStatus::Failed { kind, .. } => {
            ui::status_pill(kind.label(), danger, danger.opacity(0.14), danger)
        }
        BuildStatus::Cancelled { .. } => ui::status_pill(
            tr!("panels.cmake.pill_cancelled"),
            warning,
            warning.opacity(0.14),
            warning,
        ),
        BuildStatus::TimedOut { .. } => ui::status_pill(
            tr!("panels.cmake.pill_timed_out"),
            danger,
            danger.opacity(0.14),
            danger,
        ),
    };

    let provider_kind = st.active_provider_kind();
    let provider_label = provider_kind.map(|k| k.display_name().to_string());
    let target_kind_label = match provider_kind {
        Some(BuildProviderKind::KeilUvprojx) => st.active_keil_target().map(|t| {
            if t.output_kind == KeilOutputKind::StaticLibrary {
                tr!("panels.cmake.target_kind_static_lib").to_string()
            } else {
                tr!("panels.cmake.target_kind_executable").to_string()
            }
        }),
        Some(BuildProviderKind::Makefile) => st
            .makefile_project
            .as_ref()
            .zip(st.active_makefile_goal())
            .map(|(p, goal)| {
                if p.goal_produces_elf(goal) {
                    tr!("panels.cmake.target_kind_executable").to_string()
                } else {
                    tr!("panels.cmake.target_kind_utility_goal").to_string()
                }
            }),
        _ => None,
    };

    let preset_generator = match provider_kind {
        Some(BuildProviderKind::KeilUvprojx | BuildProviderKind::Makefile) => None,
        _ => st
            .active_configure_preset()
            .and_then(|p| p.generator.clone())
            .or_else(|| st.file_api.as_ref().map(|s| s.generator_name.clone())),
    };

    let build_dir_display = match provider_kind {
        Some(BuildProviderKind::KeilUvprojx) => st
            .active_keil_target()
            .map(|t| t.output_dir_from_uvprojx.display().to_string()),
        Some(BuildProviderKind::Makefile) => st
            .makefile_project
            .as_ref()
            .map(|p| p.build_dir_from_makefile.display().to_string()),
        _ => {
            // Pure read-only UI render: reads pre-published `effective_build_dir` from background state
            // and NEVER reads `CMakeCache.txt` synchronously on the GPUI thread (`P2-6`).
            let effective_preset_dir = st.effective_build_dir.clone().or_else(|| {
                st.active_configure_preset()
                    .and_then(|p| p.binary_dir.clone())
            });
            st.file_api
                .as_ref()
                .map(|s| s.build_dir.clone())
                .or(effective_preset_dir)
                .map(|p| {
                    wb.workspace_root_path()
                        .and_then(|root| p.strip_prefix(root).ok())
                        .map(|rel| rel.display().to_string())
                        .unwrap_or_else(|| p.display().to_string())
                })
        }
    };

    let is_cmake_only = matches!(provider_kind, Some(BuildProviderKind::Cmake) | None)
        && !st.project_config.build.is_esp_idf();
    let verify_summary_text = is_cmake_only
        .then(|| wb.active_cmake_toolchain_verification())
        .flatten()
        .map(|verif| {
            if verif.is_fully_consistent() {
                let profile_label = wb
                    .active_target_toolchain_selection()
                    .resolved_profile
                    .map(|p| p.profile_id)
                    .unwrap_or_else(|| "Arm GNU".to_string());
                tr!("panels.cmake.toolchain_verify_ok", profile = profile_label)
            } else {
                tr!("panels.cmake.toolchain_verify_mismatch").to_string()
            }
        });

    let compile_db_text = match provider_kind {
        Some(BuildProviderKind::KeilUvprojx | BuildProviderKind::Makefile) => {
            if st.generating_derived_db {
                Some(tr!("panels.cmake.compile_db_generating").to_string())
            } else if let Some(derived) = &st.derived_compile_db {
                if derived.compile_commands.is_ready_for_clangd() {
                    Some(tr!(
                        "panels.cmake.compile_db_derived_ready",
                        badge = derived.origin.badge_label(),
                        count = derived.compile_commands.entry_count
                    ))
                } else {
                    Some(tr!("panels.cmake.compile_db_invalid").to_string())
                }
            } else if let Some(err) = &st.derived_db_error {
                Some(err.clone())
            } else {
                Some(tr!("panels.cmake.compile_db_missing").to_string())
            }
        }
        _ => st.file_api.as_ref().map(|snap| {
            if snap.compile_commands.is_ready_for_clangd() {
                tr!(
                    "panels.cmake.compile_db_ready",
                    count = snap.compile_commands.entry_count
                )
            } else if snap.compile_commands.exists {
                tr!("panels.cmake.compile_db_invalid").to_string()
            } else {
                tr!("panels.cmake.compile_db_missing").to_string()
            }
        }),
    };

    let artifact_text = wb
        .active_artifact_for_current_target()
        .map(|art| {
            let name = art
                .original_elf_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| art.original_elf_path.display().to_string());
            format!("{name} ({} B)", art.elf_byte_len)
        })
        .or_else(|| match provider_kind {
            Some(BuildProviderKind::KeilUvprojx) => st
                .active_keil_target()
                .map(|t| t.artifact_path_from_uvprojx.display().to_string()),
            Some(BuildProviderKind::Makefile) => st
                .makefile_project
                .as_ref()
                .zip(st.active_makefile_goal())
                .map(|(p, goal)| {
                    p.elf_for_goal(goal)
                        .map(|elf| elf.display().to_string())
                        .unwrap_or_else(|| {
                            tr!("panels.cmake.makefile_goal_no_elf_short").to_string()
                        })
                }),
            _ => st
                .active_target_model()
                .and_then(|t| t.primary_artifact.as_ref())
                .map(|a| {
                    a.full_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| a.full_path.display().to_string())
                }),
        });

    let info_row = |label: &'static str, value: String| {
        h_flex()
            .w_full()
            .gap_2()
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(11.5))
                    .text_color(muted_fg)
                    .child(label),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_right()
                    .text_size(px(11.5))
                    .truncate()
                    .child(value),
            )
    };

    v_flex()
        .w_full()
        .p_2()
        .gap_1()
        .rounded(px(6.))
        .border_1()
        .border_color(border_color)
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(muted_fg)
                        .child(tr!("panels.cmake.label_build_status")),
                )
                .child(
                    div()
                        .id("cmake-summary-open-output")
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.open_results_tab(ResultsTab::Output, cx);
                        }))
                        .child(status_pill),
                ),
        )
        .when_some(provider_label, |card, prov| {
            card.child(info_row(tr!("panels.cmake.label_provider"), prov))
        })
        .when_some(target_kind_label, |card, kind| {
            card.child(info_row(tr!("panels.cmake.label_target_kind"), kind))
        })
        .child(info_row(
            tr!("panels.cmake.label_workspace_trust"),
            if st.trust_state.is_trusted() {
                tr!("panels.cmake.trust_trusted").to_string()
            } else {
                tr!("panels.cmake.trust_readonly").to_string()
            },
        ))
        .when_some(preset_generator, |card, generator| {
            card.child(info_row(tr!("panels.cmake.label_generator"), generator))
        })
        .when_some(build_dir_display, |card, dir| {
            card.child(info_row(tr!("panels.cmake.label_build_dir"), dir))
        })
        .when_some(verify_summary_text, |card, ver| {
            card.child(info_row(tr!("panels.cmake.label_toolchain_verify"), ver))
        })
        .when_some(compile_db_text, |card, db| {
            card.child(info_row(tr!("panels.cmake.label_compile_db"), db))
        })
        .when_some(artifact_text, |card, art| {
            card.child(info_row(tr!("panels.cmake.label_artifact"), art))
        })
        .into_any_element()
}

#[inline(never)]
fn render_cmake_alerts(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    let st = &wb.cmake_project;
    let is_cmake_family = matches!(
        st.active_provider_kind(),
        Some(BuildProviderKind::Cmake) | None
    );
    let verification = (is_cmake_family && !st.project_config.build.is_esp_idf())
        .then(|| wb.active_cmake_toolchain_verification())
        .flatten();
    let mismatch_detail = verification
        .as_ref()
        .filter(|v| !v.is_fully_consistent())
        .map(|v| v.discrepancy_messages().join("；"))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            (!st.ambiguous_entries && !st.project_config.build.is_esp_idf())
                .then(|| wb.active_target_toolchain_selection().warning)
                .flatten()
        });

    let preset_error_count = if is_cmake_family {
        st.presets
            .as_ref()
            .map(|c| {
                c.issues
                    .iter()
                    .filter(|i| i.severity == PresetIssueSeverity::Error)
                    .count()
            })
            .unwrap_or(0)
    } else {
        0
    };

    if st.project_config_error.is_none()
        && st.local_config_error.is_none()
        && st.keil_parse_error.is_none()
        && st.makefile_parse_error.is_none()
        && st.last_configure_error.is_none()
        && st.file_api_error.is_none()
        && mismatch_detail.is_none()
        && preset_error_count == 0
        && st.last_notice.is_none()
    {
        return None;
    }

    let border_color = cx.theme().border;
    let danger_color = cx.theme().danger;
    let warning_color = cx.theme().warning;
    let secondary_bg = cx.theme().secondary;

    let mut box_el = v_flex().w_full().gap_1();

    if let Some(err) = &st.project_config_error {
        box_el = box_el.child(
            div()
                .w_full()
                .px_2()
                .py_1()
                .text_xs()
                .text_color(danger_color)
                .bg(secondary_bg)
                .border_1()
                .border_color(danger_color)
                .rounded_sm()
                .child(tr!("panels.cmake.alert_project_cfg_failed", err = err)),
        );
    }

    if let Some(err) = &st.local_config_error {
        box_el = box_el.child(
            div()
                .w_full()
                .px_2()
                .py_1()
                .text_xs()
                .text_color(danger_color)
                .bg(secondary_bg)
                .border_1()
                .border_color(danger_color)
                .rounded_sm()
                .child(tr!("panels.cmake.alert_local_cfg_failed", err = err)),
        );
    }

    if let Some(err) = &st.keil_parse_error {
        box_el = box_el.child(
            div()
                .w_full()
                .px_2()
                .py_1()
                .text_xs()
                .text_color(danger_color)
                .bg(secondary_bg)
                .border_1()
                .border_color(danger_color)
                .rounded_sm()
                .child(tr!("panels.cmake.alert_keil_parse_failed", err = err)),
        );
    }

    if let Some(err) = &st.makefile_parse_error {
        box_el = box_el.child(
            div()
                .w_full()
                .px_2()
                .py_1()
                .text_xs()
                .text_color(danger_color)
                .bg(secondary_bg)
                .border_1()
                .border_color(danger_color)
                .rounded_sm()
                .child(tr!("panels.cmake.alert_makefile_parse_failed", err = err)),
        );
    }

    if let Some(err) = &st.last_configure_error {
        box_el = box_el.child(
            div()
                .w_full()
                .px_2()
                .py_1()
                .text_xs()
                .text_color(danger_color)
                .bg(secondary_bg)
                .border_1()
                .border_color(danger_color)
                .rounded_sm()
                .child(tr!("panels.cmake.alert_configure_failed", err = err)),
        );
    }

    if let Some(err) = &st.file_api_error {
        box_el = box_el.child(
            div()
                .w_full()
                .px_2()
                .py_1()
                .text_xs()
                .text_color(warning_color)
                .bg(secondary_bg)
                .border_1()
                .border_color(warning_color)
                .rounded_sm()
                .child(tr!("panels.cmake.alert_file_api_warning", err = err)),
        );
    }

    if let Some(detail) = mismatch_detail {
        box_el = box_el.child(
            div()
                .w_full()
                .px_2()
                .py_1()
                .text_xs()
                .text_color(warning_color)
                .bg(secondary_bg)
                .border_1()
                .border_color(warning_color)
                .rounded_sm()
                .child(tr!("panels.cmake.alert_compiler_mismatch", detail = detail)),
        );
    }

    if preset_error_count > 0
        && let Some(catalog) = &st.presets
    {
        for issue in catalog
            .issues
            .iter()
            .filter(|i| i.severity == PresetIssueSeverity::Error)
            .take(4)
        {
            box_el = box_el.child(
                div()
                    .w_full()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(danger_color)
                    .bg(secondary_bg)
                    .border_1()
                    .border_color(danger_color)
                    .rounded_sm()
                    .child(tr!(
                        "panels.cmake.alert_presets_error",
                        file = issue.file.display(),
                        message = issue.message
                    )),
            );
        }
    }

    if let Some(notice) = &st.last_notice {
        box_el = box_el.child(
            div()
                .w_full()
                .px_2()
                .py_1()
                .text_xs()
                .bg(secondary_bg)
                .border_1()
                .border_color(border_color)
                .rounded_sm()
                .child(notice.clone()),
        );
    }

    Some(box_el.into_any_element())
}

#[inline(never)]
fn render_preset_draft_preview(
    wb: &PinaraWorkbench,
    preview: &MinimalPresetPreview,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let st = &wb.cmake_project;
    let border_color = cx.theme().primary;
    let bg_color = cx.theme().secondary;
    let muted_fg = cx.theme().muted_foreground;
    let mode_text = if preview.will_merge_existing {
        tr!(
            "panels.cmake.draft_mode_merge",
            preserved = preview.preserved_existing_presets.join(", "),
            added = preview.added_preset_names.join(", ")
        )
    } else {
        tr!(
            "panels.cmake.draft_mode_new",
            added = preview.added_preset_names.join(", ")
        )
    };

    v_flex()
        .w_full()
        .p_2()
        .gap_1p5()
        .bg(bg_color)
        .border_1()
        .border_color(border_color)
        .rounded_sm()
        .child(
            div()
                .text_xs()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .child(tr!(
                    "panels.cmake.draft_header",
                    path = preview.target_path.display(),
                    mode = mode_text
                )),
        )
        .child(
            div()
                .id("cmake-preset-preview-json")
                .w_full()
                .max_h(px(140.))
                .overflow_y_scrollbar()
                .p_1p5()
                .text_xs()
                .text_color(muted_fg)
                .border_1()
                .border_color(cx.theme().border)
                .rounded_sm()
                .child(preview.json_preview.clone()),
        )
        .child(
            h_flex()
                .gap_1()
                .justify_end()
                .child(
                    Button::new("btn-cmake-dismiss-preview")
                        .ghost()
                        .xsmall()
                        .label(tr!("panels.cmake.btn_cancel"))
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.dismiss_minimal_preset_preview(cx);
                        })),
                )
                .child(
                    Button::new("btn-cmake-confirm-write-presets")
                        .primary()
                        .xsmall()
                        .disabled(st.writing_presets)
                        .label(if st.writing_presets {
                            tr!("panels.cmake.btn_writing")
                        } else {
                            tr!("panels.cmake.btn_confirm_write")
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.confirm_write_minimal_cmake_presets(window, cx);
                        })),
                ),
        )
        .into_any_element()
}
