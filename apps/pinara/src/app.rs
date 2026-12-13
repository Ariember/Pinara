mod background;
mod code_graph;
pub(crate) mod commands;
pub(crate) mod comparison;
pub mod cubemx;
mod custom_theme;
mod debug;
mod drag_edit;
mod edit_commands;
mod editor_preferences;
mod editor_session;
mod exit_drafts;
mod file_preferences;
pub(crate) mod find;
mod flash;
pub(crate) mod notices;
mod panes;
pub(crate) mod preference_transfer;
mod providers;
mod quick_open;
mod serial;
mod serial_view;
mod ssh;
pub(crate) mod updates;
mod vim;
pub mod workflow;
mod workspace_search;

pub use providers::LocalToolchainField;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::base::input::{
    Escape as EditorEscape, IndentInline, InputEditsEvent, MoveDown as EditorMoveDown,
    MoveUp as EditorMoveUp,
};
use gpui_kit::base::{Disableable as _, InteractiveElementExt as _, TestSupportExt as _};
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, TitleBar,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    kbd::Kbd,
    list::ListItem,
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem},
    resizable::{HandleEdge, resize_handle},
    scroll::{ScrollableElement as _, ScrollableMask},
    tree::{TreeEvent, TreeState, tree},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, Animation, AnimationExt as _, AnyElement, App, AppContext as _, Axis, ClipboardItem,
    Context, DragMoveEvent, Empty, Entity, InteractiveElement as _, IntoElement, KeyBinding,
    KeyDownEvent, ParentElement as _, PathPromptOptions, Pixels, Render, ScrollHandle,
    ScrollStrategy, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    Window, actions, div, ease_out_quint, px, relative, rems,
};
use pinara_core::{
    AppSettings, AutoSaveMode, BoundedLogBuffer, BuildActionKind, BuildFailureKind, BuildLogStream,
    BuildProviderKind, BuildRunSummary, BuildStage, BuildStatus, CmakeFileApiSnapshot,
    CmakePresetCatalog, CmakeTargetModel, CmakeToolchainVerification, ColumnUnit, CompilerFamily,
    CompilerProfileSpec, DiagnosticCollection, DirectoryFilter, DocumentId, DocumentMeta,
    ExternalChangeKind, FilePathKey, GitChangeKind, HostToolKind, InstallOutcome, InstallTarget,
    KeilCompilerKind, LineEnding, LspBindingPlan, LspBindingUnavailable, LspLifecycleStatus,
    LspOpenDocument, LspPositionEncoding, MinimalPresetPreview, OpenOcdInstallation, OutputStream,
    PackDeviceSpec, PinaraError, ProcessExitStatus, ProcessRequest, ProcessResult, ProjectConfig,
    ProjectToolchainBinding, ResolvedToolchainSelection, TabStripModel, TaskId, TextEncoding,
    ToolDetectionEntry, ToolKind, ToolPathSource, ToolchainConsistencyStatus, ToolchainProbeReport,
    UnsavedFilesPolicy, WorkflowIntent, WorkflowRunId, WorkspaceEpoch, WorkspaceId,
    WorkspaceMarkers, WorkspaceTree, WorkspaceTrustResolution, WorkspaceTrustState,
    check_lossless_encoding, compute_version_drift, find_recipe_by_id,
    lsp_diagnostics_to_build_diagnostics, normalize_text_for_save, plan_clangd_binding,
    plan_derived_clangd_binding, recommended_recipe_for_target, resolve_target_toolchain_profile,
};
use pinara_engine::{
    EngineRuntime,
    cmake::{
        BuildDirIsolationPolicy, BuildEvent, BuildFrontend, CmakeConfigureRequest,
        CmakeToolchainResolveContext, ResolvedGnuToolchain,
        configure_preset_and_read_file_api_locked,
        esp_idf::{EspIdf, EspIdfProbe},
        preview_minimal_presets, resolve_presets_and_build_dir_for_toolchain,
        suggest_minimal_preset_spec, write_minimal_presets_atomic,
    },
    document_io::{
        SaveCondition, load_document, resolve_save_target, save_document_atomic,
        save_document_checked,
    },
    format::{
        DEFAULT_MANUAL_FORMAT_TIMEOUT, DEFAULT_SAVE_FORMAT_TIMEOUT, format_document_text,
        format_selection_text, probe_all_formatters_async,
    },
    git::{
        git_blame_file, git_checkout_branch, git_pull, git_selection_history,
        git_show_file_revision, git_stage_all, git_stage_paths, git_unstage_all, git_unstage_paths,
        refresh_repo_snapshot,
    },
    install::{
        InstallProgressUpdate, QuickInstallOptions, detect_package_managers, run_quick_install,
    },
    lsp::{LspFeatureOutcome, LspService, LspServiceEvent, LspStartSessionRequest},
    packs::resolve_chip_from_pack_index,
    persistence::{
        ArtifactStore, ProjectConfigStore, current_unix_ms, diff_buffer_against_disk,
        read_disk_text_for_comparison,
    },
    process::{CancelToken, ProcessRunner},
    project_inspect::inspect_workspace_project_with_context,
    tools::{
        build_openocd_installation, infer_compiler_root_from_exe, isolated_tool_probe_working_dir,
        probe_single_tool_isolated, probe_toolchains_isolated,
    },
    watcher::{FileWatchService, WatchEvent},
    workspace::{
        DirectoryScanOptions, create_workspace_entry, delete_workspace_entry,
        inspect_workspace_root, rename_workspace_entry, reveal_in_file_manager,
        scan_directory_shallow,
        search::{TextSearchOptions, search_workspace_text},
    },
};

use crate::editor::EditorAdapter;
use crate::editor::lsp_bridge::{EditorLspBridge, LspDefinitionNavTarget};
use crate::icons::PinaraIcon;
use crate::motion;
use crate::panels::breadcrumb_picker::BreadcrumbPickerState;
use crate::panels::build_output::{
    BackgroundLogBuffer, BuildPanelState, ResultsTab, render_results_panel,
};
use crate::panels::cmake_project::{CmakeProjectState, render_cmake_sidebar_view};
use crate::panels::diagnostics::{
    DiagnosticPhaseFilter, DiagnosticSeverityFilter, DiagnosticSourceFilter, JumpTarget,
    PendingDiagnosticNavigation,
};
use crate::panels::editor_bars::{EditorBarsState, render_editor_overlay_bars};
use crate::panels::editor_context::{
    EditorBookmark, EditorContextState, ReferenceResultItem, bookmark_column_unit,
    build_editor_context_menu, render_blame_status_bar, render_bookmarks_modal,
    render_selection_history_modal, repo_relative_path,
};
use crate::panels::git::{
    GitPanelState, render_git_log_view, render_git_modal_dialog, render_git_sidebar_view,
};
use crate::panels::lsp_status::LspWorkbenchState;
use crate::panels::outline::{OutlinePanelState, render_outline_sidebar_section};
use crate::panels::quick_install::{InstallJobEntry, InstallJobUiStatus, QuickInstallState};
use crate::panels::settings::{SettingsModalState, SettingsPage, render_settings_modal};
use crate::panels::status_bar::render_workbench_status_bar;
use crate::panels::terminal::{TerminalPanelState, render_terminal_panel_body};
use crate::panels::tools_settings::ToolsSettingsState;
use crate::panels::workspace_search::{
    NewEntryDraft, SidebarView, WorkspaceSearchState, render_workspace_search_view,
};
use crate::panels::workspace_trust::{WorkspaceTrustModalState, render_workspace_trust_modal};
use crate::ui::{self, BannerTone};
use crate::workbench::{
    DocumentBanner, OpenTab, PendingCloseConfirm, SaveAsOptions, TreeRowMeta, WorkbenchConfig,
    count_loaded_tree_entries, is_placeholder_tree_id,
};

actions!(
    pinara,
    [
        NewUntitledFile,
        OpenFolder,
        OpenFile,
        SaveFile,
        SaveAs,
        SaveAllFiles,
        ReloadFile,
        CloseActiveTab,
        NextTab,
        PrevTab,
        ToggleSidebar,
        ToggleBottomPanel,
        RefreshWorkspace,
        OpenToolSettings,
        OpenCmakeProject,
        BuildProject,
        ConfigureAndBuildProject,
        RebuildProject,
        CancelBuild,
        FlashAndRunProject,
        DebugProject,
        OpenCubeMxIoc,
        OpenProblemsPanel,
        NextDiagnostic,
        PrevDiagnostic,
        TriggerLspCompletion,
        TriggerLspHover,
        TriggerLspDefinition,
        FindReferences,
        ShowCallHierarchy,
        OpenCodeGraph,
        OpenLspPanel,
        RestartLspServer,
        RunToolchainProbe,
        RunCancellableDemo,
        CancelRunningTask,
        FormatDocument,
        PasteAsPlainText,
        FindInEditor,
        ReplaceInEditor,
        GoToLine,
        ToggleBreakpoint,
        OpenGitPanel,
        ToggleReadOnly,
        ToggleTerminal,
        NewTerminalTab,
        OpenSerialPanel,
    ]
);

const MAX_LOG_LINES: usize = 400;

pub fn bind_shortcuts(cx: &mut App) {
    commands::bind(cx);
}

const DEFAULT_SIDEBAR_WIDTH: f32 = 300.0;
const MIN_SIDEBAR_WIDTH: f32 = 230.0;
const MAX_SIDEBAR_WIDTH: f32 = 520.0;
const DEFAULT_INSPECTION_WIDTH: f32 = 356.;
const MIN_INSPECTION_WIDTH: f32 = 272.;
const INSPECTION_GAP: f32 = 6.;

const DEFAULT_BOTTOM_PANEL_HEIGHT: f32 = 246.0;
const MIN_BOTTOM_PANEL_HEIGHT: f32 = 96.0;
const MAX_BOTTOM_PANEL_HEIGHT: f32 = 600.0;
const DEFAULT_RESULTS_PANEL_HEIGHT: f32 = 280.0;
const MIN_RESULTS_PANEL_HEIGHT: f32 = 140.0;
const MAX_RESULTS_PANEL_HEIGHT: f32 = 640.0;
const TITLEBAR_HEIGHT_PX: f32 = 40.0;
const ACTIVITY_BAR_WIDTH_PX: f32 = 42.0;
const TITLEBAR_LEFT_PAD_PX: f32 = 4.0;
const SIDEBAR_CARD_GAP_PX: f32 = 6.0;
const SIDEBAR_CARD_RADIUS_PX: f32 = 10.0;
/// Merge the sidebar and editor cards near the end of the collapse animation.
const SIDEBAR_SEAM_FUSED_PX: f32 = 38.0;
const SIDEBAR_SEAM_MERGE_SPAN_PX: f32 = 20.0;

// GPUI sizes each Windows caption button to TITLE_BAR_HEIGHT, even on a taller bar.
fn caption_width() -> Pixels {
    if cfg!(windows) {
        gpui_kit::component::TITLE_BAR_HEIGHT * 3.
    } else {
        px(0.)
    }
}

fn inspection_width_for(requested: Pixels, available: Pixels) -> Pixels {
    let max = (available - px(280. + INSPECTION_GAP)).clamp(px(MIN_INSPECTION_WIDTH), px(720.));
    requested.clamp(px(MIN_INSPECTION_WIDTH), max)
}

fn sidebar_seam_progress(sidebar_occupied_w: Pixels) -> f32 {
    ((f32::from(sidebar_occupied_w) - SIDEBAR_SEAM_FUSED_PX) / SIDEBAR_SEAM_MERGE_SPAN_PX)
        .clamp(0.0, 1.0)
}

#[derive(Clone)]
struct SidebarResizeDrag;

impl Render for SidebarResizeDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

#[derive(Clone)]
struct InspectionResizeDrag;

impl Render for InspectionResizeDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

#[derive(Clone)]
struct BottomPanelResizeDrag;

impl Render for BottomPanelResizeDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

#[derive(Clone)]
struct ResultsPanelResizeDrag;

impl Render for ResultsPanelResizeDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ProcessUiState {
    Idle,
    Running { task_id: TaskId, label: String },
    Finished { summary: String },
}

enum PendingCloseAction {
    Close(PendingCloseConfirm),
    Delete {
        path: PathBuf,
        epoch: WorkspaceEpoch,
    },
}

fn tree_relative_path<'a>(path: &'a Path, root: &Path) -> Option<&'a Path> {
    let root_key = FilePathKey::from_path(root);
    let ancestor = path
        .ancestors()
        .find(|ancestor| FilePathKey::from_path(ancestor) == root_key)?;
    path.strip_prefix(ancestor).ok()
}

pub struct PinaraWorkbench {
    pub(crate) runtime: EngineRuntime,
    workbench_focus: gpui_kit::FocusHandle,
    modal_return_editor: Option<DocumentId>,

    // Workspace & File Tree (E-02)
    pub(crate) workspace: Option<WorkspaceTree>,
    next_workspace_id: u64,
    pub(crate) workspace_epoch: WorkspaceEpoch,
    directory_filter: DirectoryFilter,
    tree_state: Entity<TreeState>,
    tree_row_meta: std::rc::Rc<HashMap<String, TreeRowMeta>>,
    pending_reveal_path: Option<PathBuf>,
    workspace_scan_cancels: Vec<CancelToken>,
    sidebar_visible: bool,
    sidebar_width: Pixels,
    dragging_sidebar: bool,
    inspection_width: Pixels,
    dragging_inspection: bool,
    sidebar_view: SidebarView,
    pub(crate) workspace_search: WorkspaceSearchState,
    new_entry: Option<NewEntryDraft>,
    tree_mutation_paths: Vec<PathBuf>,
    last_new_entry_is_dir: bool,
    new_entry_input: Entity<InputState>,
    tree_expand_gen: u64,
    last_tree_expand: Option<(String, u64, Instant)>,
    pub(crate) terminal_panel_visible: bool,
    bottom_panel_height: Pixels,
    dragging_bottom_panel: bool,
    pub(crate) results_tab: Option<ResultsTab>,
    results_panel_height: Pixels,
    dragging_results_panel: bool,

    // Multi-Tab Editor (E-02 / E-03)
    pub(crate) tab_strip: TabStripModel,
    pub(crate) tabs: HashMap<DocumentId, OpenTab>,
    tab_scroll_handle: ScrollHandle,
    panes: panes::EditorPanes,
    pending_opens: HashMap<FilePathKey, PathBuf>,
    save_as_targets: HashSet<FilePathKey>,
    pending_close: Option<PendingCloseAction>,
    document_banner: Option<DocumentBanner>,
    last_closed_path: Option<PathBuf>,
    next_doc_id: u64,
    save_as_prompt_open: bool,
    pending_save_as_queue: VecDeque<(DocumentId, Option<TextEncoding>, bool)>,

    // External File Watching (E-04)
    file_watcher: Option<FileWatchService>,
    _watch_task: Task<()>,
    pub(crate) workspace_input_version: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub(crate) workflow_save_timeout: std::time::Duration,
    pub(crate) serial_release_timeout: std::time::Duration,
    pub(crate) workflow_esp_debug_timeout: std::time::Duration,
    artifact_store: ArtifactStore,
    flash_store: pinara_engine::persistence::FlashRecordStore,
    debug_inspection_store: pinara_engine::persistence::DebugInspectionStore,
    flash_panel: flash::FlashPanel,
    debug_panel: debug::DebugPanel,
    drag_edit: drag_edit::DragEdit,
    serial_panel: serial::SerialPanel,
    serial_view: serial_view::SerialViewState,
    pending_window_close_after_saves: bool,
    external_reload_count: u64,

    // Document Outline, Git Source Control, Editor Find/Goto Bars, and Formatter
    pub(crate) outline_panel: OutlinePanelState,
    pub(crate) git_panel: GitPanelState,
    pub(crate) breadcrumb_picker: BreadcrumbPickerState,
    pub(crate) editor_bars: EditorBarsState,
    pub(crate) editor_context: EditorContextState,
    format_tasks: HashMap<DocumentId, PendingFormat>,

    // Settings Modal & Persisted User Preferences (`settings.toml`)
    pub(crate) settings_ui: SettingsModalState,
    pub(crate) updates: updates::UpdateState,
    pub(crate) installed_by_setup: bool,
    settings_save_request: u64,
    zoom_remainder: f32,
    quick_open: quick_open::QuickOpen,
    editor_session: editor_session::EditorSession,
    exit_drafts: exit_drafts::ExitDrafts,
    vim: vim::VimState,
    background: background::Background,
    pub(crate) custom_theme_ui: custom_theme::CustomThemeUiState,
    pub(crate) preference_transfer: preference_transfer::PreferenceTransfer,

    // Workspace Trust First-Open Prompt & Decision Evaluation
    pub(crate) workspace_trust_modal: Option<WorkspaceTrustModalState>,
    workspace_root_ready_epoch: Option<WorkspaceEpoch>,
    workspace_trust_evaluated_epoch: Option<WorkspaceEpoch>,

    // Tool Detection & Local Settings (R-02)
    pub(crate) tools_settings: ToolsSettingsState,

    // Quick Install for Missing Toolchains, Language Server & Formatters
    pub(crate) quick_install: QuickInstallState,

    // CMake Presets & File API Project Model (M2 / B-01)
    pub(crate) cmake_project: CmakeProjectState,

    // CMake Configure/Build Orchestration & Bounded Output Logs (M2 / B-02)
    pub(crate) build_panel: BuildPanelState,

    // Integrated Terminal Dock (multi-tab ConPTY terminal)
    pub(crate) terminal_panel: TerminalPanelState,
    ssh: ssh::SshPanel,

    // clangd Language Service Lifecycle, Diagnostics & Semantic Features (M2 / L-03)
    pub(crate) lsp_state: LspWorkbenchState,
    code_graph: Option<code_graph::GraphOverlay>,

    // STM32CubeMX `.ioc` Integration & Top-Bar Workflow Pipeline (B2-05 / W2-01)
    pub(crate) cubemx_state: cubemx::CubeMxWorkbenchState,
    pub(crate) workflow_state: workflow::WorkflowPipelineState,

    // Background Tasks & Output
    next_io_task_id: u64,
    pub(crate) io_tasks: HashMap<u64, Task<()>>,
    next_task_id: u64,
    pub(crate) status_notice: String,
    pub(crate) notices: notices::Notices,
    success_notice: Option<(String, Task<()>)>,
    process_state: ProcessUiState,
    active_cancel: Option<CancelToken>,
    pub(crate) output_lines: BackgroundLogBuffer,
    _subscriptions: Vec<Subscription>,
    _proc_task: Task<()>,
}

enum SaveStart {
    Started,
    AlreadyRunning,
    Prompted,
    Blocked,
}

struct PendingFormat {
    cancel: CancelToken,
    save_after: bool,
    _task: Task<()>,
}

fn suggested_save_name_for_untitled(display_name: &str, language_id: &str) -> String {
    let ext = match language_id {
        "c" => Some("c"),
        "cpp" => Some("cpp"),
        "cmake" => Some("cmake"),
        "rust" => Some("rs"),
        "json" => Some("json"),
        "toml" => Some("toml"),
        "yaml" => Some("yaml"),
        "markdown" => Some("md"),
        "python" => Some("py"),
        "javascript" => Some("js"),
        "typescript" => Some("ts"),
        "tsx" => Some("tsx"),
        "go" => Some("go"),
        "bash" => Some("sh"),
        "html" => Some("html"),
        "css" => Some("css"),
        "sql" => Some("sql"),
        "java" => Some("java"),
        "csharp" => Some("cs"),
        "lua" => Some("lua"),
        "zig" => Some("zig"),
        "asm" => Some("s"),
        "ld" => Some("ld"),
        _ => None,
    };
    match ext {
        Some(ext) => format!("{display_name}.{ext}"),
        None => display_name.to_string(),
    }
}

impl Drop for PinaraWorkbench {
    fn drop(&mut self) {
        self.updates.cancel();
        self.workflow_state.cancel_active();
        self.flash_panel.cancel();
        self.serial_panel.shutdown();
        self.cancel_workspace_scans();
        self.tools_settings.cancel_all_probes();
        self.quick_install.cancel_all();
        self.cmake_project.cancel_all();
        self.workspace_search.cancel();
        self.git_panel.cancel();
        self.git_panel.workspace_cancel.cancel();
        self.git_panel.log.cancel_tasks();
        self.breadcrumb_picker.cancel_in_flight();
        self.editor_context.cancel_all();
        for format in self.format_tasks.values() {
            format.cancel.cancel();
        }
        self.build_panel.cancel_active();
        self.terminal_panel.close_all();
        self.lsp_state.service.shutdown_nowait();
        if let Some(cancel) = &self.active_cancel {
            cancel.cancel();
        }
        if let Some(watcher) = &self.file_watcher {
            watcher.shutdown();
        }
    }
}

pub(crate) struct WorkspaceOpened(pub PathBuf);

impl gpui_kit::EventEmitter<WorkspaceOpened> for PinaraWorkbench {}

impl PinaraWorkbench {
    #[cfg(test)]
    pub fn new_with_config(
        runtime: EngineRuntime,
        initial_folder: Option<PathBuf>,
        initial_file: Option<PathBuf>,
        config: WorkbenchConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::initialize(
            runtime,
            initial_folder,
            initial_file,
            config,
            None,
            window,
            cx,
        )
    }

    pub fn initialize(
        runtime: EngineRuntime,
        initial_folder: Option<PathBuf>,
        initial_file: Option<PathBuf>,
        config: WorkbenchConfig,
        startup_settings: Option<
            Result<pinara_engine::persistence::LoadedAppSettings, pinara_core::PinaraError>,
        >,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let tree_state = cx.new(|cx| TreeState::new(cx));
        let tree_sub = cx.subscribe_in(&tree_state, window, Self::on_tree_event);

        let artifact_store = match config.artifact_cache_dir {
            Some(dir) => ArtifactStore::new(dir),
            None => ArtifactStore::default_platform_store(),
        };

        let workspace_input_version = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1));
        let workflow_save_timeout = config.workflow_save_timeout;
        let serial_release_timeout = config.serial_release_timeout;
        let workflow_esp_debug_timeout = config.workflow_esp_debug_timeout;
        let (file_watcher, watch_task, watch_init_warning) =
            match FileWatchService::start_with_input_version(
                &runtime.handle(),
                config.watch_config,
                workspace_input_version.clone(),
            ) {
                Ok((service, mut watch_rx)) => {
                    let task = cx.spawn_in(window, async move |this, window| {
                        while let Some(event) = watch_rx.recv().await {
                            let updated = this.update_in(window, |this, window, cx| {
                                this.handle_watch_event(event, window, cx);
                            });
                            if updated.is_err() {
                                break;
                            }
                        }
                    });
                    (Some(service), task, None)
                }
                Err(err) => (None, Task::ready(()), Some(err.to_string())),
            };

        let view_for_close = cx.entity();
        window.on_window_should_close(cx, move |window, cx| {
            view_for_close.update(cx, |this, cx| this.handle_window_should_close(window, cx))
        });

        let (lsp_service, mut lsp_rx) = LspService::spawn(&runtime.handle());
        let lsp_event_task = cx.spawn_in(window, async move |this, window| {
            while let Some(event) = lsp_rx.recv().await {
                let updated = this.update_in(window, |this, window, cx| {
                    this.handle_lsp_service_event(event, window, cx);
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        let lsp_state = LspWorkbenchState::new(lsp_service, lsp_event_task);

        let debug_inspection_store =
            pinara_engine::persistence::DebugInspectionStore::for_config_or_platform(
                config.config_dir.as_deref(),
            );
        let editor_session = editor_session::EditorSession::new(config.config_dir.as_deref());
        let exit_drafts = exit_drafts::ExitDrafts::new(config.config_dir.as_deref());
        let (settings_ui, settings_subs) =
            SettingsModalState::new(config.config_dir.clone(), window, cx);
        let (tools_settings, tools_subs) = ToolsSettingsState::new(
            config.config_dir,
            config.tool_discovery_override,
            window,
            cx,
        );
        let (workspace_search, search_subs) = WorkspaceSearchState::new(window, cx);
        let (git_panel, git_subs) = GitPanelState::new(window, cx);
        let (editor_bars, bars_subs) = EditorBarsState::new(window, cx);
        let (serial_view, serial_subs) = serial_view::SerialViewState::new(window, cx);
        let (cubemx_state, cubemx_subs) = cubemx::CubeMxWorkbenchState::new(window, cx);
        let new_entry_input = cx.new(|cx| InputState::new(window, cx));
        let new_entry_sub = cx.subscribe_in(
            &new_entry_input,
            window,
            |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.commit_new_entry(window, cx),
                InputEvent::Blur => this.cancel_new_entry(cx),
                _ => {}
            },
        );
        let activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active()
                && this.settings_ui.config_loaded
                && this.settings_ui.config.language == pinara_core::LanguagePreference::System
            {
                this.refresh_display_language(window, cx);
            }
        });
        let appearance_sub = cx.observe_window_appearance(window, |this, window, cx| {
            if this.settings_ui.config.theme == pinara_core::AppThemePreference::System {
                ui::apply_window_typography(&this.settings_ui.config, window, cx);
            }
        });
        let mut subscriptions = vec![tree_sub, new_entry_sub, activation_sub, appearance_sub];
        subscriptions.extend(settings_subs);
        subscriptions.extend(tools_subs);
        subscriptions.extend(search_subs);
        subscriptions.extend(git_subs);
        subscriptions.extend(bars_subs);
        subscriptions.extend(serial_subs);
        subscriptions.extend(cubemx_subs);

        let workbench_focus = cx.focus_handle();
        workbench_focus.focus(window, cx);
        let mut workbench = Self {
            runtime,
            workbench_focus,
            modal_return_editor: None,
            workspace: None,
            next_workspace_id: 1,
            workspace_epoch: WorkspaceEpoch(0),
            directory_filter: DirectoryFilter::default(),
            tree_state,
            tree_row_meta: std::rc::Rc::new(HashMap::new()),
            pending_reveal_path: None,
            workspace_scan_cancels: Vec::new(),
            sidebar_visible: true,
            sidebar_width: px(DEFAULT_SIDEBAR_WIDTH),
            dragging_sidebar: false,
            inspection_width: px(DEFAULT_INSPECTION_WIDTH),
            dragging_inspection: false,
            sidebar_view: SidebarView::Files,
            workspace_search,
            new_entry: None,
            tree_mutation_paths: Vec::new(),
            last_new_entry_is_dir: false,
            new_entry_input,
            tree_expand_gen: 0,
            last_tree_expand: None,
            terminal_panel_visible: true,
            bottom_panel_height: px(DEFAULT_BOTTOM_PANEL_HEIGHT),
            dragging_bottom_panel: false,
            results_tab: None,
            results_panel_height: px(DEFAULT_RESULTS_PANEL_HEIGHT),
            dragging_results_panel: false,
            tab_strip: TabStripModel::new(),
            tabs: HashMap::new(),
            tab_scroll_handle: ScrollHandle::new(),
            panes: panes::EditorPanes::default(),
            pending_opens: HashMap::new(),
            save_as_targets: HashSet::new(),
            pending_close: None,
            document_banner: None,
            last_closed_path: None,
            next_doc_id: 1,
            save_as_prompt_open: false,
            pending_save_as_queue: VecDeque::new(),
            file_watcher,
            _watch_task: watch_task,
            workspace_input_version,
            workflow_save_timeout,
            serial_release_timeout,
            workflow_esp_debug_timeout,
            artifact_store,
            flash_store: pinara_engine::persistence::FlashRecordStore::default_platform_store(),
            debug_inspection_store,
            flash_panel: flash::FlashPanel::default(),
            debug_panel: debug::DebugPanel::default(),
            drag_edit: Default::default(),
            serial_panel: serial::SerialPanel::default(),
            serial_view,
            pending_window_close_after_saves: false,
            external_reload_count: 0,
            outline_panel: OutlinePanelState::default(),
            git_panel,
            breadcrumb_picker: BreadcrumbPickerState::new(),
            editor_bars,
            editor_context: EditorContextState::new(),
            format_tasks: HashMap::new(),
            settings_ui,
            updates: Default::default(),
            installed_by_setup: false,
            settings_save_request: 0,
            zoom_remainder: 0.,
            quick_open: quick_open::QuickOpen::default(),
            editor_session,
            exit_drafts,
            vim: vim::VimState::default(),
            background: background::Background::default(),
            custom_theme_ui: custom_theme::CustomThemeUiState::default(),
            preference_transfer: Default::default(),
            workspace_trust_modal: None,
            workspace_root_ready_epoch: None,
            workspace_trust_evaluated_epoch: None,
            tools_settings,
            quick_install: QuickInstallState::new(),
            cmake_project: CmakeProjectState::new(),
            build_panel: BuildPanelState::new(),
            terminal_panel: TerminalPanelState::new(),
            ssh: ssh::SshPanel::new(window, cx),
            lsp_state,
            code_graph: None,
            cubemx_state,
            workflow_state: workflow::WorkflowPipelineState::new(),
            next_io_task_id: 1,
            io_tasks: HashMap::new(),
            next_task_id: 1,
            status_notice: String::new(),
            notices: Default::default(),
            success_notice: None,
            process_state: ProcessUiState::Idle,
            active_cancel: None,
            output_lines: BackgroundLogBuffer::with_capacity(MAX_LOG_LINES),
            _subscriptions: subscriptions,
            _proc_task: Task::ready(()),
        };

        workbench.push_log(pinara_core::tr!(
            "workbench.interaction.log_workbench_started"
        ));
        if let Some(warn) = watch_init_warning {
            workbench.push_log(pinara_core::tr!(
                "workbench.interaction.log_watcher_warning",
                message = &warn
            ));
        }

        let initial_typography = startup_settings
            .as_ref()
            .and_then(|res| res.as_ref().ok())
            .map(|loaded| &loaded.settings)
            .unwrap_or(&workbench.settings_ui.config);
        ui::apply_window_typography(initial_typography, window, cx);

        workbench.start_startup_settings_load(startup_settings, initial_file.is_none(), window, cx);
        if config.auto_probe_tools_on_startup {
            workbench.start_startup_tools_load_and_probe(window, cx);
        }

        workbench.ensure_inspection_inputs(window, cx);
        if let Some(folder) = initial_folder {
            workbench.open_folder(folder, window, cx);
        }
        if let Some(file) = initial_file {
            workbench.open_path(file, window, cx);
        }

        workbench
    }

    pub(crate) fn alloc_io_task_id(&mut self) -> u64 {
        let id = self.next_io_task_id;
        self.next_io_task_id += 1;
        id
    }

    pub fn active_tab_path(&self) -> Option<&Path> {
        self.active_tab()
            .filter(|t| !t.meta.is_untitled)
            .map(|t| t.meta.path.as_path())
    }

    fn active_tab(&self) -> Option<&OpenTab> {
        let id = self.tab_strip.active_id()?;
        self.tabs.get(&id)
    }

    fn active_tab_mut(&mut self) -> Option<&mut OpenTab> {
        let id = self.tab_strip.active_id()?;
        self.tabs.get_mut(&id)
    }

    pub(crate) fn push_log(&mut self, line: impl Into<String>) {
        if self.output_lines.len() >= MAX_LOG_LINES {
            self.output_lines.pop_front();
        }
        self.output_lines
            .push_back((current_unix_ms(), line.into()));
        if self.build_panel.auto_scroll {
            self.build_panel.log_scroll_handle.scroll_to_bottom();
        }
    }

    fn cancel_workspace_scans(&mut self) {
        for token in self.workspace_scan_cancels.drain(..) {
            token.cancel();
        }
    }

    fn sync_tree_state(&mut self, cx: &mut Context<Self>) {
        let projection = match &self.workspace {
            Some(ws) => self.project_file_tree(ws),
            None => Default::default(),
        };
        self.tree_row_meta = std::rc::Rc::new(projection.rows);

        let preferred_selected_id = self
            .active_tab()
            .filter(|t| !t.meta.is_untitled)
            .map(|t| SharedString::from(FilePathKey::from_path(&t.meta.path).as_str().to_string()))
            .or_else(|| {
                self.tree_state
                    .read(cx)
                    .selected_item()
                    .map(|item| item.id.clone())
            });

        self.tree_state.update(cx, |state, cx| {
            state.set_items(projection.items, cx);
            if let Some(id) = preferred_selected_id
                && let Some(ix) = state.index_of(&id)
            {
                state.set_selected_index(Some(ix), cx);
            }
        });
    }

    fn sync_tree_selection_to_active_tab(&mut self, cx: &mut Context<Self>) {
        let Some(active) = self.active_tab().filter(|t| !t.meta.is_untitled) else {
            return;
        };
        let key = FilePathKey::from_path(&active.meta.path);
        let target_id = SharedString::from(key.as_str().to_string());
        self.tree_state.update(cx, |state, cx| {
            if let Some(ix) = state.index_of(&target_id) {
                state.set_selected_index(Some(ix), cx);
            }
        });
    }

    /// Opens a workspace root directory asynchronously (read-only scan; never executes CMake).
    pub fn open_folder(&mut self, folder: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.exit_drafts.cancel();
        self.drag_edit.cancel();
        self.cancel_quick_open(cx);
        self.cancel_workspace_scans();
        self.pending_reveal_path = None;
        self.workspace_trust_modal = None;
        self.workspace_root_ready_epoch = None;
        self.workspace_trust_evaluated_epoch = None;
        self.cmake_project.reset_for_workspace();
        self.workspace_search.cancel();
        self.workspace_search.set_result(None);
        self.workspace_search.error = None;
        self.reset_workspace_git(window, cx);
        self.breadcrumb_picker.reset_for_workspace();
        self.results_tab = None;
        self.new_entry = None;
        self.build_panel.reset_for_workspace();
        self.success_notice = None;
        self.flash_panel = flash::FlashPanel::default();
        self.debug_panel = debug::DebugPanel::default();
        self.serial_panel.reset_for_workspace();
        self.serial_view.reset_for_workspace(window, cx);
        self.refresh_debug_rows(cx);
        self.lsp_state.reset_for_workspace();
        self.code_graph = None;
        self.cubemx_state.reset_for_workspace();
        self.workflow_state.reset_for_workspace();
        self.clear_all_editor_diagnostics(cx);

        let ws_id = WorkspaceId(self.next_workspace_id);
        self.next_workspace_id += 1;
        let epoch = WorkspaceEpoch(self.workspace_epoch.0.saturating_add(1));
        self.workspace_epoch = epoch;

        self.workspace = Some(WorkspaceTree::new(
            ws_id,
            epoch,
            folder.clone(),
            WorkspaceMarkers::default(),
        ));
        self.reset_and_load_debug_inspection_for_workspace(folder.clone(), window, cx);
        self.sidebar_visible = true;
        self.sync_tree_state(cx);
        self.status_notice.clear();
        self.notices = Default::default();
        cx.notify();

        let cancel = CancelToken::new();
        self.workspace_scan_cancels.push(cancel.clone());
        let options = DirectoryScanOptions {
            filter: self.directory_filter.clone(),
            ..DirectoryScanOptions::default()
        };

        let handle = self.runtime.handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.spawn(async move {
            let res = inspect_workspace_root(folder, options, cancel).await;
            let _ = tx.send(res);
        });

        let io_id = self.alloc_io_task_id();
        let task = cx.spawn_in(window, async move |this, window| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, window, cx| {
                this.io_tasks.remove(&io_id);
                // Stale-result protection across rapid folder switches
                if this.workspace_epoch != epoch {
                    return;
                }

                match result {
                    Ok((normalized_root, markers, listing)) => {
                        let count = listing.entries.len();
                        let truncated = listing.truncated;
                        let mut tree =
                            WorkspaceTree::new(ws_id, epoch, normalized_root.clone(), markers);
                        tree.apply_listing(listing);
                        let badges = tree.markers.summary_badges();
                        this.workspace = Some(tree);
                        this.sync_tree_state(cx);
                        if let Some(watcher) = &this.file_watcher {
                            watcher.set_workspace(epoch, Some(normalized_root.clone()));
                        }

                        let badge_suffix = if badges.is_empty() {
                            String::new()
                        } else {
                            pinara_core::tr!(
                                "workbench.interaction.workspace_detected_badges_suffix",
                                badges = badges.join(", ")
                            )
                        };
                        let trunc_suffix = if truncated {
                            pinara_core::tr!("workbench.interaction.workspace_truncated_suffix")
                        } else {
                            ""
                        };
                        this.status_notice.clear();
                        this.push_log(pinara_core::tr!(
                            "workbench.interaction.log_workspace_scanned",
                            path = normalized_root.display(),
                            count = count,
                            trunc_suffix = trunc_suffix,
                            badge_suffix = &badge_suffix
                        ));
                        this.workspace_root_ready_epoch = Some(epoch);
                        this.refresh_workspace_ioc_files(cx);
                        this.load_latest_flash_record(normalized_root.clone(), cx);
                        this.load_local_device_context(normalized_root.clone(), cx);
                        this.record_recent_folder(&normalized_root, cx);
                        cx.emit(WorkspaceOpened(normalized_root));
                        this.refresh_cmake_workspace_readonly(window, cx);
                        this.evaluate_workspace_trust_if_ready(window, cx);
                    }
                    Err(pinara_core::PinaraError::Cancelled(_)) => {}
                    Err(err) => {
                        if let Some(ws) = this.workspace.as_mut() {
                            let root_key = ws.root.key.clone();
                            ws.mark_failed(&root_key, err.to_string());
                        }
                        this.sync_tree_state(cx);
                        this.report_error(pinara_core::tr!(
                            "workbench.interaction.status_open_folder_failed",
                            err = &err
                        ));
                        this.push_log(pinara_core::tr!(
                            "workbench.interaction.log_open_folder_failed",
                            err = &err
                        ));
                    }
                }
                cx.notify();
            });
        });
        self.io_tasks.insert(io_id, task);
    }

    fn on_tree_event(
        &mut self,
        _tree: &Entity<TreeState>,
        event: &TreeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            TreeEvent::Expanded(id) => {
                if is_placeholder_tree_id(id.as_ref()) {
                    return;
                }
                let chain_keys: Vec<FilePathKey> = self
                    .tree_row_meta
                    .get(id.as_ref())
                    .map(|m| m.chain_keys.clone())
                    .filter(|keys| !keys.is_empty())
                    .unwrap_or_else(|| vec![FilePathKey::from_path(Path::new(id.as_ref()))]);
                let leaf_key = chain_keys.last().cloned().unwrap();
                let load_target = self.workspace.as_mut().and_then(|ws| {
                    for key in &chain_keys {
                        ws.set_expanded(key, true);
                    }
                    let node = ws.find_node(&leaf_key)?;
                    if node.needs_load() {
                        Some((ws.epoch, node.path.clone(), node.key.clone()))
                    } else {
                        None
                    }
                });
                if let Some((epoch, dir_path, key)) = load_target {
                    self.tree_expand_gen = self.tree_expand_gen.saturating_add(1);
                    self.last_tree_expand = Some((
                        id.to_string(),
                        self.tree_expand_gen,
                        cx.background_executor().now(),
                    ));
                    self.load_directory_children(epoch, dir_path, key, window, cx);
                } else {
                    self.tree_expand_gen = self.tree_expand_gen.saturating_add(1);
                    self.last_tree_expand = Some((
                        id.to_string(),
                        self.tree_expand_gen,
                        cx.background_executor().now(),
                    ));
                    cx.notify();
                }
            }
            TreeEvent::Collapsed(id) => {
                if is_placeholder_tree_id(id.as_ref()) {
                    return;
                }
                let dir_key = FilePathKey::from_path(Path::new(id.as_ref()));
                if let Some(ws) = self.workspace.as_mut() {
                    ws.set_expanded(&dir_key, false);
                }
                if self
                    .last_tree_expand
                    .as_ref()
                    .is_some_and(|(dir_id, _, _)| dir_id == id.as_ref())
                {
                    self.last_tree_expand = None;
                }
                cx.notify();
            }
        }
    }

    /// Programmatically expands a directory node in the file tree and triggers on-demand loading.
    #[cfg(test)]
    pub fn expand_directory_in_tree(
        &mut self,
        dir_path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dir_key = FilePathKey::from_path(dir_path);
        let load_target = self.workspace.as_mut().and_then(|ws| {
            if !ws.set_expanded(&dir_key, true) {
                return None;
            }
            let node = ws.find_node(&dir_key)?;
            Some((
                ws.epoch,
                node.path.clone(),
                node.key.clone(),
                node.needs_load(),
            ))
        });
        if let Some((epoch, path, key, needs_load)) = load_target {
            if needs_load {
                self.load_directory_children(epoch, path, key, window, cx);
            } else {
                self.sync_tree_state(cx);
                cx.notify();
            }
        }
    }

    fn load_directory_children(
        &mut self,
        epoch: WorkspaceEpoch,
        dir_path: PathBuf,
        dir_key: FilePathKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ws) = self.workspace.as_mut() {
            if ws.epoch != epoch {
                return;
            }
            ws.mark_loading(&dir_key);
        }
        self.sync_tree_state(cx);
        cx.notify();

        let cancel = CancelToken::new();
        self.workspace_scan_cancels.push(cancel.clone());
        let options = DirectoryScanOptions {
            filter: self.directory_filter.clone(),
            ..DirectoryScanOptions::default()
        };

        let handle = self.runtime.handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.spawn(async move {
            let res = scan_directory_shallow(dir_path, options, cancel).await;
            let _ = tx.send(res);
        });

        let io_id = self.alloc_io_task_id();
        let task = cx.spawn_in(window, async move |this, window| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, window, cx| {
                this.io_tasks.remove(&io_id);
                if this.workspace_epoch != epoch {
                    return;
                }
                match result {
                    Ok(listing) => {
                        let loaded_key = listing.directory_key.clone();
                        let mut auto_follow: Option<(PathBuf, FilePathKey)> = None;
                        if let Some(ws) = this.workspace.as_mut() {
                            ws.apply_listing(listing);
                            // Auto-expand a single-child directory chain when the user expanded a non-root dir,
                            // so compact folders like `apps / pinara` unfold immediately on one click.
                            if loaded_key != ws.root.key
                                && let Some(node) = ws.find_node(&loaded_key)
                                && node.expanded
                                && matches!(
                                    node.load_state,
                                    pinara_core::DirectoryLoadState::Loaded { truncated: false }
                                )
                                && node.children.len() == 1
                                && node.children[0].is_dir()
                                && node.children[0].needs_load()
                            {
                                let child_path = node.children[0].path.clone();
                                let child_key = node.children[0].key.clone();
                                let depth = child_path
                                    .strip_prefix(&ws.root_path)
                                    .map(|rel| rel.components().count())
                                    .unwrap_or(usize::MAX);
                                if depth <= 4 {
                                    ws.set_expanded(&child_key, true);
                                    auto_follow = Some((child_path, child_key));
                                }
                            }
                        }
                        this.sync_tree_state(cx);
                        if this.pending_reveal_path.is_some() {
                            this.continue_pending_reveal(window, cx);
                        } else if let Some((child_path, child_key)) = auto_follow {
                            this.load_directory_children(epoch, child_path, child_key, window, cx);
                        }
                    }
                    Err(pinara_core::PinaraError::Cancelled(_)) => {}
                    Err(err) => {
                        if let Some(ws) = this.workspace.as_mut() {
                            ws.mark_failed(&dir_key, err.to_string());
                        }
                        this.pending_reveal_path = None;
                        this.sync_tree_state(cx);
                        this.push_log(pinara_core::tr!(
                            "workbench.interaction.log_read_dir_failed",
                            err = &err
                        ));
                    }
                }
                cx.notify();
            });
        });
        self.io_tasks.insert(io_id, task);
    }

    /// Expands ancestor directories (loading unloaded ones on demand) and selects/scrolls to
    /// the currently active open file in the sidebar tree.
    pub fn locate_active_file_in_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active_path) = self.active_tab_path().map(Path::to_path_buf) else {
            self.report_warning(
                pinara_core::tr!("workbench.interaction.status_no_open_file_to_locate").to_string(),
            );
            cx.notify();
            return;
        };
        self.reveal_path_in_tree(active_path, window, cx);
    }

    pub fn reveal_path_in_tree(
        &mut self,
        target_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
        let cleaned_target = pinara_core::strip_windows_verbatim_prefix(&target_path);
        if !self.is_path_in_workspace(&cleaned_target) {
            self.pending_reveal_path = None;
            self.report_warning(
                pinara_core::tr!("workbench.interaction.status_file_outside_workspace").to_string(),
            );
            cx.notify();
            return;
        }
        let _ = ws;
        self.pending_reveal_path = Some(cleaned_target);
        self.continue_pending_reveal(window, cx);
    }

    fn continue_pending_reveal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target_path) = self.pending_reveal_path.clone() else {
            return;
        };
        let Some(ws) = self.workspace.as_mut() else {
            self.pending_reveal_path = None;
            return;
        };

        let root_path = ws.root_path.clone();
        let Ok(rel) = target_path.strip_prefix(&root_path) else {
            self.pending_reveal_path = None;
            return;
        };

        let mut dir_ancestors = Vec::new();
        let mut cursor = root_path.clone();
        if let Some(parent_rel) = rel.parent() {
            for comp in parent_rel.components() {
                cursor.push(comp.as_os_str());
                dir_ancestors.push(cursor.clone());
            }
        }

        let epoch = ws.epoch;
        let mut need_load: Option<(PathBuf, FilePathKey)> = None;
        let mut waiting_inflight = false;

        for ancestor in &dir_ancestors {
            let key = FilePathKey::from_path(ancestor);
            let Some(node) = ws.find_node(&key) else {
                // Ancestor not yet present (e.g. hidden/ignored by filter)
                self.pending_reveal_path = None;
                self.report_warning(
                    pinara_core::tr!("workbench.interaction.status_file_in_hidden_or_ignored_dir")
                        .to_string(),
                );
                cx.notify();
                return;
            };
            let is_loading = matches!(node.load_state, pinara_core::DirectoryLoadState::Loading);
            let needs_load = node.needs_load();
            let node_path = node.path.clone();
            ws.set_expanded(&key, true);
            if needs_load {
                need_load = Some((node_path, key));
                break;
            }
            if is_loading {
                waiting_inflight = true;
                break;
            }
        }

        if let Some((path, key)) = need_load {
            self.load_directory_children(epoch, path, key, window, cx);
            return;
        }
        if waiting_inflight {
            self.sync_tree_state(cx);
            cx.notify();
            return;
        }

        self.pending_reveal_path = None;
        self.sync_tree_state(cx);
        let target_id =
            SharedString::from(FilePathKey::from_path(&target_path).as_str().to_string());
        let mut revealed = false;
        self.tree_state.update(cx, |state, cx| {
            if let Some(ix) = state.index_of(&target_id) {
                state.set_selected_index(Some(ix), cx);
                state.scroll_to_item(ix, ScrollStrategy::Center);
                revealed = true;
            }
        });
        if revealed {
            self.report_success(pinara_core::tr!(
                "workbench.interaction.status_located_in_tree",
                path = target_path.display()
            ));
        }
        cx.notify();
    }

    pub fn refresh_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
        let epoch = ws.epoch;
        let root_path = ws.root_path.clone();
        let root_key = ws.root.key.clone();
        let expanded_subdirs = ws.expanded_subdirectory_paths();

        self.load_directory_children(epoch, root_path, root_key, window, cx);
        for subdir in expanded_subdirs {
            let key = FilePathKey::from_path(&subdir);
            self.load_directory_children(epoch, subdir, key, window, cx);
        }
        self.report_info(
            pinara_core::tr!("workbench.interaction.status_refreshing_workspace_tree").to_string(),
        );
        cx.notify();
    }

    /// Directory new entries are created in: the selected folder, the selected file's folder, or the root.
    fn new_entry_parent_dir(&self, cx: &App) -> Option<PathBuf> {
        let root = self.workspace_root_path()?.to_path_buf();
        let selected = self
            .tree_state
            .read(cx)
            .selected_item()
            .map(|i| i.id.to_string());
        let dir = selected
            .and_then(|id| self.tree_row_meta.get(&id).cloned())
            .and_then(|m| {
                if m.is_dir {
                    Some(m.path)
                } else {
                    m.path.parent().map(Path::to_path_buf)
                }
            })
            .filter(|d| self.is_path_in_workspace(d) || *d == root);
        Some(dir.unwrap_or(root))
    }

    pub fn begin_new_entry(&mut self, is_dir: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(parent) = self.new_entry_parent_dir(cx) else {
            return;
        };
        self.begin_new_entry_in(parent, is_dir, window, cx);
    }

    pub fn begin_new_entry_in(
        &mut self,
        parent: PathBuf,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.last_new_entry_is_dir = is_dir;
        self.new_entry = Some(NewEntryDraft {
            parent,
            is_dir,
            rename_from: None,
        });
        self.new_entry_input.update(cx, |input, cx| {
            input.set_placeholder(
                if is_dir {
                    pinara_core::tr!("workbench.interaction.placeholder_new_folder_name")
                } else {
                    pinara_core::tr!("workbench.interaction.placeholder_new_file_name")
                },
                window,
                cx,
            );
            input.set_value(String::new(), window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    pub fn begin_rename_entry(
        &mut self,
        target: PathBuf,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(parent) = target.parent().map(Path::to_path_buf) else {
            return;
        };
        let current_name = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.last_new_entry_is_dir = is_dir;
        self.new_entry = Some(NewEntryDraft {
            parent,
            is_dir,
            rename_from: Some(target),
        });
        self.new_entry_input.update(cx, |input, cx| {
            input.set_placeholder(
                pinara_core::tr!("workbench.interaction.placeholder_rename_entry"),
                window,
                cx,
            );
            input.set_value(current_name, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn cancel_new_entry(&mut self, cx: &mut Context<Self>) {
        if self.new_entry.take().is_some() {
            cx.notify();
        }
    }

    fn tree_path_is_mutating(&self, path: &Path) -> bool {
        self.tree_mutation_paths
            .iter()
            .any(|root| tree_relative_path(path, root).is_some())
    }

    fn needs_close_confirmation(&self, tab: &OpenTab) -> bool {
        if tab.meta.is_untitled {
            return false;
        }
        tab.meta.external_change_kind == ExternalChangeKind::DeletedOrRenamed
            || self.tree_path_is_mutating(&tab.meta.path)
    }

    fn can_start_tree_mutation(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.tree_mutation_paths.is_empty()
            || !self.pending_opens.is_empty()
            || self.tabs.values().any(|tab| tab.is_saving)
        {
            self.report_warning(
                pinara_core::tr!("workbench.interaction.status_wait_for_file_ops").to_string(),
            );
            cx.notify();
            return false;
        }
        true
    }

    fn update_renamed_tabs(&mut self, old_path: &Path, new_path: &Path, cx: &mut Context<Self>) {
        if old_path == new_path {
            return;
        }
        let new_path = pinara_core::strip_windows_verbatim_prefix(new_path);
        let renamed: Vec<_> = self
            .tabs
            .iter()
            .filter_map(|(&id, tab)| {
                if tab.meta.is_untitled {
                    return None;
                }
                let relative = tree_relative_path(&tab.meta.path, old_path)?;
                let path = if relative.as_os_str().is_empty() {
                    new_path.clone()
                } else {
                    new_path.join(relative)
                };
                Some((id, tab.meta.path.clone(), path))
            })
            .collect();
        for (doc_id, previous_path, path) in renamed {
            self.invalidate_code_graph(&previous_path, cx);
            self.invalidate_code_graph(&path, cx);
            let tab = self.tabs.get_mut(&doc_id).expect("open renamed tab");
            tab.meta.path = path.clone();
            tab.meta.path_key = FilePathKey::from_path(&path);
            tab.meta.lsp_binding.synced_version = None;
            tab.pending_reload = None;
            tab.set_comparison(None);
            tab.editor.set_language_from_path(Some(&path), cx);
            self.tab_strip
                .update_path(doc_id, path.clone())
                .expect("rename target checked before starting filesystem operation");
            self.lsp_state.service.update_document_identity(
                doc_id,
                path.clone(),
                tab.meta.encoding,
                tab.meta.version,
                tab.editor.snapshot_text(cx),
                None,
            );
            if let Some(watcher) = &self.file_watcher {
                watcher.unwatch_document(previous_path);
                watcher.watch_document(path, tab.meta.disk_fingerprint.clone());
            }
        }
        if self.tab_strip.active_id().is_some_and(|id| {
            self.tabs.get(&id).is_some_and(|tab| {
                !tab.meta.is_untitled && tree_relative_path(&tab.meta.path, &new_path).is_some()
            })
        }) {
            self.document_banner = None;
        }
    }

    /// Creates or renames the drafted file/folder on the engine runtime (never overwrites),
    /// then refreshes the parent directory and opens/reveals the entry.
    fn commit_new_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .new_entry
            .as_ref()
            .is_some_and(|draft| draft.rename_from.is_some())
            && !self.can_start_tree_mutation(cx)
        {
            return;
        }
        let Some(draft) = self.new_entry.take() else {
            return;
        };
        let name = self.new_entry_input.read(cx).value().trim().to_string();
        cx.notify();
        if name.is_empty() {
            return;
        }
        let epoch = self.workspace_epoch;
        let is_dir = draft.is_dir;
        let parent = draft.parent;
        let rename_from = draft.rename_from;
        let destination = parent.join(&name);
        if self.tree_path_is_mutating(&destination) {
            self.report_warning(
                pinara_core::tr!("workbench.interaction.status_path_mutating_retry").to_string(),
            );
            cx.notify();
            return;
        }
        if let Some(old_path) = &rename_from {
            for (&doc_id, tab) in &self.tabs {
                if tab.meta.is_untitled {
                    continue;
                }
                if let Some(relative) = tree_relative_path(&tab.meta.path, old_path)
                    && self
                        .tab_strip
                        .find_by_path(&destination.join(relative))
                        .is_some_and(|other| other != doc_id)
                {
                    self.report_warning(
                        pinara_core::tr!(
                            "workbench.interaction.status_rename_target_open_in_other_tab"
                        )
                        .to_string(),
                    );
                    cx.notify();
                    return;
                }
            }
            self.tree_mutation_paths = vec![old_path.clone(), destination];
            for tab in self.tabs.values_mut() {
                if !tab.meta.is_untitled && tree_relative_path(&tab.meta.path, old_path).is_some() {
                    tab.pending_reload = None;
                }
            }
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        let parent_for_task = parent.clone();
        let rename_for_task = rename_from.clone();
        self.runtime.handle().spawn(async move {
            let res = if let Some(from) = rename_for_task {
                tokio::time::timeout(Duration::from_secs(10), rename_workspace_entry(from, name))
                    .await
            } else {
                tokio::time::timeout(
                    Duration::from_secs(10),
                    create_workspace_entry(parent_for_task, name, is_dir),
                )
                .await
            };
            let _ = tx.send(res);
        });
        let io_id = self.alloc_io_task_id();
        let task = cx.spawn_in(window, async move |this, window| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, window, cx| {
                this.io_tasks.remove(&io_id);
                if let Some(old_path) = &rename_from {
                    this.tree_mutation_paths.clear();
                    if let Ok(Ok(path)) = &result {
                        this.update_renamed_tabs(old_path, path, cx);
                    }
                }
                if this.workspace_epoch != epoch {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(Ok(path)) => {
                        this.breadcrumb_picker.invalidate_cache();
                        let parent_key = FilePathKey::from_path(&parent);
                        if let Some(ws) = this.workspace.as_mut() {
                            ws.set_expanded(&parent_key, true);
                        }
                        this.load_directory_children(epoch, parent, parent_key, window, cx);
                        if rename_from.is_some() {
                            this.report_success(pinara_core::tr!(
                                "workbench.interaction.status_renamed_to",
                                path = path.display()
                            ));
                        } else {
                            this.report_success(pinara_core::tr!(
                                "workbench.interaction.status_created_path",
                                path = path.display()
                            ));
                            if !is_dir {
                                this.open_path(path.clone(), window, cx);
                            }
                        }
                        this.reveal_path_in_tree(path, window, cx);
                        if this.settings_ui.config.git_enabled {
                            this.refresh_git_status(window, cx);
                        }
                    }
                    Ok(Err(err)) => {
                        this.report_error(pinara_core::tr!(
                            "workbench.interaction.status_file_op_failed",
                            err = &err
                        ));
                        this.push_log(pinara_core::tr!(
                            "workbench.interaction.log_file_op_failed",
                            err = &err
                        ));
                    }
                    Err(_) => {
                        this.report_error(
                            pinara_core::tr!("workbench.interaction.status_file_op_timeout")
                                .to_string(),
                        );
                    }
                }
                cx.notify();
            });
        });
        self.io_tasks.insert(io_id, task);
    }

    pub fn cancel_workspace_search(&mut self, cx: &mut Context<Self>) {
        self.workspace_search.cancel();
        cx.notify();
    }

    /// Full-text search over the workspace on the engine runtime with cancel, 30 s timeout and stale-result guard.
    pub fn start_workspace_search(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_search_is_composing(cx) {
            return;
        }
        self.workspace_search.cancel();
        self.workspace_search.set_result(None);
        self.workspace_search.error = None;
        let Some(root) = self.workspace_root_path().map(Path::to_path_buf) else {
            cx.notify();
            return;
        };
        if query.is_empty() {
            cx.notify();
            return;
        }
        let cancel = CancelToken::new();
        let search_epoch = self.workspace_search.epoch;
        let ws_epoch = self.workspace_epoch;
        self.workspace_search.cancel = Some(cancel.clone());
        self.workspace_search.running = true;
        self.workspace_search.error = None;
        self.workspace_search.query = query.clone();
        let options: TextSearchOptions = self.workspace_search_options(cx);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let cancel_for_timeout = cancel.clone();
        self.runtime.handle().spawn(async move {
            let res = tokio::time::timeout(
                Duration::from_secs(30),
                search_workspace_text(root, query, options, cancel),
            )
            .await;
            if res.is_err() {
                cancel_for_timeout.cancel(); // stop the blocking walker too
            }
            let _ = tx.send(res);
        });
        self.workspace_search.task = cx.spawn_in(window, async move |this, window| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, _window, cx| {
                let st = &mut this.workspace_search;
                if st.epoch != search_epoch || this.workspace_epoch != ws_epoch {
                    return;
                }
                st.running = false;
                st.cancel = None;
                match result {
                    Ok(Ok(res)) => st.set_result(Some(res)),
                    Ok(Err(pinara_core::PinaraError::Cancelled(_))) => {}
                    Ok(Err(err)) => {
                        st.error = Some(pinara_core::tr!(
                            "workbench.interaction.error_search_failed",
                            err = &err
                        ));
                    }
                    Err(_) => {
                        st.error = Some(
                            pinara_core::tr!("workbench.interaction.error_search_timeout")
                                .to_string(),
                        );
                    }
                }
                if let Some(err) = &st.error {
                    this.notices.error(err.clone());
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    pub fn open_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.record_navigation(cx);
        self.open_path_with_encoding(path, None, window, cx);
    }

    pub fn open_path_with_encoding(
        &mut self,
        path: PathBuf,
        explicit_encoding: Option<TextEncoding>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_or_reload_path(path, None, explicit_encoding, window, cx);
    }

    pub fn reopen_tab_with_encoding(
        &mut self,
        doc_id: DocumentId,
        encoding: TextEncoding,
        force_discard_dirty: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((path, is_dirty, is_untitled)) = self
            .tabs
            .get(&doc_id)
            .map(|t| (t.meta.path.clone(), t.meta.is_dirty(), t.meta.is_untitled))
        else {
            return;
        };
        if is_untitled {
            self.report_warning(
                pinara_core::tr!("workbench.interaction.status_untitled_cannot_reopen_encoding")
                    .to_string(),
            );
            cx.notify();
            return;
        }

        if is_dirty && !force_discard_dirty {
            self.document_banner = Some(DocumentBanner::DirtyReopenEncoding {
                doc_id,
                path: path.clone(),
                encoding,
            });
            self.status_notice = pinara_core::tr!(
                "workbench.interaction.status_dirty_reopen_encoding_confirm",
                encoding = encoding.label()
            );
            cx.notify();
            return;
        }

        self.document_banner = None;
        self.open_or_reload_path_inner(path, Some(doc_id), Some(encoding), true, window, cx);
    }

    pub fn convert_tab_encoding(
        &mut self,
        doc_id: DocumentId,
        target_encoding: TextEncoding,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.get(&doc_id).is_some_and(|tab| tab.is_saving) {
            self.report_warning(pinara_core::tr!("workbench.panes.wait_for_save").into());
            cx.notify();
            return;
        }
        let Some((snapshot, current_encoding)) = self
            .tabs
            .get(&doc_id)
            .map(|t| (t.editor.snapshot_text(cx), t.meta.encoding))
        else {
            return;
        };
        if current_encoding == target_encoding {
            return;
        }

        if let Err(PinaraError::LossyEncoding {
            offending_char,
            line,
            column,
            ..
        }) = check_lossless_encoding(&snapshot, target_encoding)
        {
            self.document_banner = Some(DocumentBanner::LossyEncoding {
                doc_id,
                target_path: None,
                encoding: target_encoding,
                offending_char,
                line,
                column,
                close_after_save: false,
            });
            self.status_notice = pinara_core::tr!(
                "workbench.interaction.status_lossy_convert_blocked",
                encoding = target_encoding.label(),
                line = line,
                column = column,
                ch = offending_char
            );
            self.push_log(pinara_core::tr!(
                "workbench.interaction.log_lossy_convert_rejected",
                from = current_encoding.label(),
                to = target_encoding.label(),
                line = line,
                column = column,
                ch = offending_char
            ));
            cx.notify();
            return;
        }

        if let Some(tab) = self.tabs.get_mut(&doc_id) {
            tab.meta.encoding = target_encoding;
            tab.meta.lsp_binding.utf8_compatible = target_encoding.is_utf8();
            tab.meta.mark_edited();
            self.pending_window_close_after_saves = false;
            let dirty = tab.meta.is_dirty();
            let is_untitled = tab.meta.is_untitled;
            let path_display = tab.meta.path.display().to_string();
            let doc_path = tab.meta.path.clone();
            let doc_version = tab.meta.version;
            let snapshot = tab.editor.snapshot_text(cx);
            self.tab_strip.set_dirty(doc_id, dirty);
            self.document_banner = None;
            if !is_untitled {
                self.invalidate_code_graph(&doc_path, cx);
                self.lsp_state.service.update_document_identity(
                    doc_id,
                    doc_path,
                    target_encoding,
                    doc_version,
                    snapshot,
                    None,
                );
            }

            let lsp_note = target_encoding
                .lsp_compatibility_note()
                .map(|n| pinara_core::tr!("workbench.interaction.paren_note_suffix", note = n))
                .unwrap_or_default();
            self.report_success(pinara_core::tr!(
                "workbench.interaction.status_target_encoding_changed",
                encoding = target_encoding.label(),
                lsp_note = &lsp_note
            ));
            self.push_log(pinara_core::tr!(
                "workbench.interaction.log_target_encoding_changed",
                path = &path_display,
                encoding = target_encoding.label(),
                lsp_note = &lsp_note
            ));
            cx.notify();
        }
    }

    pub fn dismiss_document_banner(&mut self, cx: &mut Context<Self>) {
        if self.document_banner.take().is_some() {
            self.status_notice =
                pinara_core::tr!("workbench.interaction.status_dismissed_document_banner")
                    .to_string();
            cx.notify();
        }
    }

    fn open_or_reload_path(
        &mut self,
        path: PathBuf,
        reload_target: Option<DocumentId>,
        explicit_encoding: Option<TextEncoding>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = reload_target {
            if let Some(tab) = self.tabs.get(&id)
                && tab.meta.path_key == FilePathKey::from_path(&path)
            {
                self.reopen_tab_with_encoding(
                    id,
                    explicit_encoding.unwrap_or(tab.meta.encoding),
                    false,
                    window,
                    cx,
                );
            }
        } else {
            self.open_or_reload_path_inner(path, None, explicit_encoding, true, window, cx);
        }
    }

    fn open_or_reload_path_inner(
        &mut self,
        path: PathBuf,
        reload_target: Option<DocumentId>,
        explicit_encoding: Option<TextEncoding>,
        activate_on_reload: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tree_path_is_mutating(&path)
            || self
                .save_as_targets
                .contains(&FilePathKey::from_path(&path))
        {
            self.complete_pane_preview(&path, None, window, cx);
            if self
                .build_panel
                .diagnostics
                .pending_navigation
                .take_if(|nav| nav.target_key == FilePathKey::from_path(&path))
                .is_some()
            {
                self.finish_navigation(false, cx);
            }
            self.report_warning(
                pinara_core::tr!("workbench.interaction.status_path_mutating_retry").to_string(),
            );
            cx.notify();
            return;
        }
        if reload_target.is_none() {
            if let Some(existing_id) = self.tab_strip.find_by_path(&path) {
                if let Some(enc) = explicit_encoding {
                    self.reopen_tab_with_encoding(existing_id, enc, false, window, cx);
                } else {
                    self.activate_tab(existing_id, window, cx);
                    self.maybe_consume_pending_navigation(existing_id, window, cx);
                }
                return;
            }
            let raw_key = FilePathKey::from_path(&path);
            if self.pending_opens.contains_key(&raw_key) {
                // An explicit navigation may re-request a superseded tree preview.
                self.discard_stale_pane_preview(&path);
                return;
            }
            self.pending_opens.insert(raw_key, path.clone());
        }

        let doc_id = reload_target.unwrap_or_else(|| {
            let id = DocumentId(self.next_doc_id);
            self.next_doc_id += 1;
            id
        });
        let io_id = self.alloc_io_task_id();
        let raw_key = FilePathKey::from_path(&path);
        let reload_version = if let Some(id) = reload_target {
            let Some(tab) = self.tabs.get_mut(&id) else {
                return;
            };
            if tab.is_saving || tab.editor.is_composing(cx) {
                self.report_warning(
                    pinara_core::tr!("workbench.interaction.status_reload_blocked_saving_or_ime")
                        .to_string(),
                );
                cx.notify();
                return;
            }
            tab.pending_reload = Some(io_id);
            Some(tab.meta.version)
        } else {
            None
        };
        let original_path = path.clone();
        let display_path = path.display().to_string();
        if activate_on_reload || reload_target.is_none() {
            self.status_notice.clear();
        }
        cx.notify();

        let handle = self.runtime.handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.spawn(async move {
            let res = load_document(doc_id, path, explicit_encoding).await;
            let _ = tx.send(res);
        });

        let task = cx.spawn_in(window, async move |this, window| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, window, cx| {
                this.io_tasks.remove(&io_id);
                if let Some(id) = reload_target {
                    let Some(tab) = this.tabs.get_mut(&id) else {
                        return;
                    };
                    if tab.pending_reload != Some(io_id) {
                        return;
                    }
                    tab.pending_reload = None;
                    if tab.meta.path_key != raw_key {
                        return;
                    }
                    if Some(tab.meta.version) != reload_version
                        || tab.is_saving
                        || tab.editor.is_composing(cx)
                    {
                        this.report_warning(pinara_core::tr!(
                            "workbench.interaction.status_reload_skipped_kept_edits",
                            path = &display_path
                        ));
                        cx.notify();
                        return;
                    }
                } else {
                    this.pending_opens.remove(&raw_key);
                    if !this.accept_editor_session_open(&original_path, cx)
                        || this.discard_stale_pane_preview(&original_path)
                    {
                        cx.notify();
                        return;
                    }
                }

                match result {
                    Ok(loaded) => {
                        let clear_banner = activate_on_reload
                            || reload_target.is_none()
                            || reload_target.is_some_and(|id| {
                                this.document_banner
                                    .as_ref()
                                    .is_some_and(|banner| banner.belongs_to(id, &original_path))
                            });
                        if clear_banner {
                            this.document_banner = None;
                        }
                        let line_ending = loaded.meta.line_ending;
                        let encoding = loaded.meta.encoding;
                        let encoding_label = encoding.label();
                        let lsp_note = encoding
                            .lsp_compatibility_note()
                            .map(|n| format!(" | {n}"))
                            .unwrap_or_default();
                        let path_ref = loaded.meta.path.clone();

                        if let Some(target_id) = reload_target
                            && let Some(existing) = this.tabs.get_mut(&target_id)
                        {
                            let reloaded_text = loaded.normalized_text.clone();
                            existing.suppress_next_change = true;
                            existing.editor.load_text(
                                loaded.normalized_text,
                                Some(&path_ref),
                                window,
                                cx,
                            );
                            existing.suppress_next_change = false;
                            let mut updated_meta = loaded.meta;
                            updated_meta.id = target_id;
                            updated_meta.version = existing.meta.version.saturating_add(1);
                            updated_meta.saved_version = updated_meta.version;
                            let new_fp = updated_meta.disk_fingerprint.clone();
                            let new_version = updated_meta.version;
                            let new_encoding = updated_meta.encoding;
                            existing.meta = updated_meta;
                            existing.set_comparison(None);
                            existing.is_saving = false;
                            this.tab_strip.set_dirty(target_id, false);
                            this.invalidate_code_graph(&path_ref, cx);
                            this.lsp_state.service.update_document_identity(
                                target_id,
                                path_ref.clone(),
                                new_encoding,
                                new_version,
                                reloaded_text,
                                None,
                            );
                            if let Some(watcher) = &this.file_watcher {
                                watcher.update_document_fingerprint(path_ref.clone(), new_fp);
                            }
                            if activate_on_reload {
                                this.activate_tab(target_id, window, cx);
                                this.status_notice.clear();
                            }
                            this.push_log(pinara_core::tr!(
                                "workbench.interaction.log_reloaded_file",
                                path = path_ref.display(),
                                encoding = encoding_label,
                                line_ending = line_ending.label(),
                                lsp_note = &lsp_note
                            ));
                            cx.notify();
                            return;
                        }

                        if this.save_as_targets.contains(&loaded.meta.path_key) {
                            this.complete_pane_preview(&original_path, None, window, cx);
                            this.report_warning(
                                pinara_core::tr!("workbench.interaction.status_wait_for_file_ops")
                                    .to_string(),
                            );
                            cx.notify();
                            return;
                        }
                        // Canonicalized path deduplication (handles relative vs absolute / Windows casing)
                        if let Some(existing_id) = this.tab_strip.find_by_path(&path_ref) {
                            this.complete_pane_preview(&original_path, None, window, cx);
                            this.activate_tab(existing_id, window, cx);
                            this.apply_diagnostics_to_tab(existing_id, cx);
                            this.status_notice.clear();
                            let _ = this.maybe_consume_pending_navigation(existing_id, window, cx)
                                || this.finish_debug_navigation(existing_id, window, cx);
                            cx.notify();
                            return;
                        }

                        let initial_text_for_lsp = loaded.normalized_text.clone();
                        let assigned_id = loaded.meta.id;
                        let (editor, subscription, edits_subscription) = this
                            .create_document_editor(
                                assigned_id,
                                loaded.normalized_text,
                                Some(&path_ref),
                                window,
                                cx,
                            );
                        let initial_fp = loaded.meta.disk_fingerprint.clone();
                        let open_doc_for_lsp = LspOpenDocument {
                            document_id: assigned_id,
                            path: path_ref.clone(),
                            encoding,
                            document_version: loaded.meta.version,
                            text: initial_text_for_lsp,
                            language_id_override: None,
                        };
                        let tab = OpenTab {
                            meta: loaded.meta,
                            editor,
                            markdown_preview: None,
                            table: Default::default(),
                            disk_snapshot: None,
                            comparison: Default::default(),
                            comparison_label: None,
                            pending_comparison: None,
                            is_saving: false,
                            delayed_save: None,
                            pending_reload: None,
                            gutter_preview_enabled: false,
                            suppress_next_change: false,
                            normalizing_for_save: false,
                            _subscription: subscription,
                            _edits_subscription: edits_subscription,
                        };
                        this.autosave_before_tab_switch(assigned_id, window, cx);
                        this.tabs.insert(assigned_id, tab);
                        this.tab_strip
                            .open_or_activate(assigned_id, path_ref.clone());
                        this.complete_pane_preview(&original_path, Some(assigned_id), window, cx);
                        this.lsp_state.service.open_document(open_doc_for_lsp);
                        if this.workspace.is_none()
                            && pinara_core::lsp_language_id_for_path(&path_ref).is_some()
                        {
                            this.reconcile_lsp_session(false, cx);
                        }
                        if let Some(watcher) = &this.file_watcher {
                            watcher.watch_document(path_ref.clone(), initial_fp);
                        }
                        this.last_closed_path = None;
                        this.sync_tree_selection_to_active_tab(cx);
                        this.apply_diagnostics_to_tab(assigned_id, cx);
                        this.sync_debug_rows(assigned_id, cx);

                        this.status_notice.clear();
                        let jumped = this.maybe_consume_pending_navigation(assigned_id, window, cx)
                            || this.finish_debug_navigation(assigned_id, window, cx);
                        if !jumped && let Some(active) = this.tabs.get(&assigned_id) {
                            let focus_editor = active.editor.entity().clone();
                            window.defer(cx, move |window, cx| {
                                focus_editor.update(cx, |state, cx| state.focus(window, cx));
                            });
                        }

                        this.push_log(pinara_core::tr!(
                            "workbench.interaction.log_loaded_file",
                            path = path_ref.display(),
                            encoding = encoding_label,
                            line_ending = line_ending.label(),
                            lsp_note = &lsp_note
                        ));
                        this.record_recent_file(assigned_id, window, cx);
                        cx.notify();
                    }
                    Err(
                        err @ (PinaraError::InvalidUtf8 { .. } | PinaraError::DecodeFailed { .. }),
                    ) => {
                        this.complete_pane_preview(&original_path, None, window, cx);
                        if this
                            .build_panel
                            .diagnostics
                            .pending_navigation
                            .as_ref()
                            .is_some_and(|nav| nav.target_key == raw_key)
                        {
                            this.build_panel.diagnostics.pending_navigation = None;
                            this.finish_navigation(false, cx);
                        }
                        let msg = err.to_string();
                        this.document_banner = Some(DocumentBanner::DecodeFailed {
                            path: original_path.clone(),
                            reload_target,
                            error_message: msg.clone(),
                        });
                        this.status_notice = pinara_core::tr!(
                            "workbench.interaction.status_decode_failed",
                            msg = &msg
                        );
                        this.push_log(pinara_core::tr!(
                            "workbench.interaction.log_encoding_message",
                            msg = &msg
                        ));
                        cx.notify();
                    }
                    Err(err) => {
                        this.complete_pane_preview(&original_path, None, window, cx);
                        let nav = this
                            .build_panel
                            .diagnostics
                            .pending_navigation
                            .take_if(|nav| {
                                nav.target_key == raw_key
                                    && nav.workspace_epoch == this.workspace_epoch
                            });
                        if nav.is_some() {
                            this.finish_navigation(false, cx);
                        }
                        let missing = matches!(&err, PinaraError::FileIo { source, .. }
                            if source.kind() == std::io::ErrorKind::NotFound);
                        this.report_error(match nav.map(|nav| nav.target) {
                            Some(JumpTarget::Definition(..)) if missing => pinara_core::tr!(
                                "workbench.build.lsp_def_file_missing",
                                path = original_path.display()
                            ),
                            Some(JumpTarget::Bookmark(_)) if missing => pinara_core::tr!(
                                "workbench.actions.bookmark_file_missing",
                                path = original_path.display()
                            ),
                            _ => pinara_core::tr!(
                                "workbench.interaction.status_open_failed",
                                err = &err
                            ),
                        });
                        this.push_log(pinara_core::tr!(
                            "workbench.interaction.log_error_message",
                            msg = &err
                        ));
                        cx.notify();
                    }
                }
            });
        });
        self.io_tasks.insert(io_id, task);
    }

    fn create_document_editor(
        &self,
        assigned_id: DocumentId,
        text: String,
        path: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (EditorAdapter, Subscription, Subscription) {
        let mut editor = EditorAdapter::new_with_text(text, path, window, cx);
        if path.is_none() {
            editor.set_untitled_language(&self.settings_ui.config.default_new_file_language, cx);
        }
        editor.apply_settings(&self.settings_ui.config, window, cx);
        let editor_entity = editor.entity().clone();
        let bridge = EditorLspBridge::new(
            assigned_id,
            self.lsp_state.service.clone(),
            self.runtime.handle(),
        );
        let weak_wb = cx.entity().downgrade();
        let on_navigate = std::rc::Rc::new(
            move |target: LspDefinitionNavTarget, window: &mut Window, cx: &mut App| {
                // The input is still borrowed here. Navigation reads its cursor for history.
                let weak_wb = weak_wb.clone();
                window.defer(cx, move |window, cx| {
                    let _ = weak_wb.update(cx, |wb, cx| {
                        if wb.active_tab_id_live() == Some(assigned_id) {
                            wb.navigate_to_lsp_definition(target, window, cx);
                        }
                    });
                });
            },
        );
        editor.install_lsp_bridge(bridge, on_navigate, cx);

        let edits_subscription = cx.subscribe(
            &editor_entity,
            move |this, _, event: &InputEditsEvent, cx| {
                let Some(tab) = this.tabs.get(&assigned_id) else {
                    return;
                };
                if tab.meta.is_untitled || tab.suppress_next_change || tab.editor.is_composing(cx) {
                    return;
                }
                let byte_edits = EditorAdapter::input_edits_event_to_byte_edits(event);
                if byte_edits.is_empty() {
                    return;
                }
                let next_version = tab.meta.version.saturating_add(1);
                let snapshot = tab.editor.entity().read(cx).text().clone();
                this.lsp_state.service.apply_edits_with_snapshot(
                    assigned_id,
                    next_version,
                    byte_edits,
                    move || snapshot.to_string(),
                );
            },
        );
        let subscription =
            cx.subscribe_in(&editor_entity, window, move |this, _, event, window, cx| {
                if matches!(event, InputEvent::Change) {
                    if let Some(tab) = this.tabs.get_mut(&assigned_id) {
                        if tab.suppress_next_change {
                            return;
                        }
                        tab.meta.mark_edited();
                        if !std::mem::take(&mut tab.normalizing_for_save) {
                            this.pending_window_close_after_saves = false;
                        }
                        this.tab_strip.set_dirty(assigned_id, tab.meta.is_dirty());
                        if !tab.meta.is_untitled {
                            let edited_path = tab.meta.path.clone();
                            this.invalidate_code_graph(&edited_path, cx);
                            this.mark_document_changed(&edited_path);
                            this.schedule_delayed_save(assigned_id, window, cx);
                        }
                        this.promote_pane_preview(assigned_id);
                    }
                    cx.notify();
                }
            });

        (editor, subscription, edits_subscription)
    }

    /// Creates a new VS Code-style in-memory untitled temporary tab (`Untitled-1`, `Untitled-2`, ...).
    ///
    /// Nothing is written to the project or disk until the user explicitly saves the tab.
    pub fn new_untitled_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) -> DocumentId {
        self.close_tool_settings(window, cx);
        let assigned_id = DocumentId(self.next_doc_id);
        self.next_doc_id += 1;

        let name = self.tab_strip.next_untitled_name();
        let line_ending = LineEnding::default_for_platform();
        let meta = DocumentMeta::new_untitled(assigned_id, name.clone(), line_ending);
        self.open_memory_tab(meta, String::new(), None, window, cx);
        self.report_success(pinara_core::tr!(
            "workbench.interaction.status_new_untitled_created",
            name = &name
        ));
        self.push_log(pinara_core::tr!(
            "workbench.interaction.log_new_untitled_created",
            name = &name
        ));
        assigned_id
    }

    fn open_memory_tab(
        &mut self,
        meta: DocumentMeta,
        text: String,
        syntax: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let assigned_id = meta.id;
        let name = meta.display_name();
        let (editor, subscription, edits_subscription) =
            self.create_document_editor(assigned_id, text, syntax, window, cx);
        let tab = OpenTab {
            markdown_preview: None,
            table: Default::default(),
            meta,
            editor,
            disk_snapshot: None,
            comparison: Default::default(),
            comparison_label: None,
            pending_comparison: None,
            is_saving: false,
            delayed_save: None,
            pending_reload: None,
            gutter_preview_enabled: false,
            suppress_next_change: false,
            normalizing_for_save: false,
            _subscription: subscription,
            _edits_subscription: edits_subscription,
        };
        let focus_editor = tab.editor.entity().clone();
        self.tabs.insert(assigned_id, tab);
        self.autosave_before_tab_switch(assigned_id, window, cx);
        self.tab_strip.open_untitled(assigned_id, name);
        if let Some(ix) = self.tab_strip.index_of(assigned_id) {
            self.tab_scroll_handle.scroll_to_item(ix);
        }
        window.defer(cx, move |window, cx| {
            focus_editor.update(cx, |state, cx| state.focus(window, cx));
        });

        cx.notify();
    }

    fn autosave_before_tab_switch(
        &mut self,
        next_id: DocumentId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev_active = self.tab_strip.active_id();
        if prev_active != Some(next_id) {
            self.record_navigation(cx);
        }
        if prev_active != Some(next_id)
            && self.settings_ui.config.auto_save == AutoSaveMode::OnTabSwitch
            && let Some(prev_id) = prev_active
        {
            self.autosave_document(prev_id, window, cx);
        }
    }

    pub fn activate_tab(
        &mut self,
        doc_id: DocumentId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.autosave_before_tab_switch(doc_id, window, cx);
        if !self.tab_strip.set_active(doc_id) {
            return;
        }
        self.on_pane_tab_activated(doc_id);
        self.sync_bookmarks_for_tab(doc_id, cx);
        self.sync_debug_rows(doc_id, cx);
        if self.settings_ui.config.auto_reveal {
            self.sync_tree_selection_to_active_tab(cx);
        }
        if let Some(tab) = self.tabs.get(&doc_id) {
            let focus_editor = tab.editor.entity().clone();
            let ext_kind = tab.meta.external_change_kind;
            let ext_path = tab.meta.path.clone();
            window.defer(cx, move |window, cx| {
                focus_editor.update(cx, |state, cx| state.focus(window, cx));
            });
            let can_replace_banner = self.document_banner.is_none()
                || matches!(
                    &self.document_banner,
                    Some(
                        DocumentBanner::ExternalModified { doc_id: cur, .. }
                        | DocumentBanner::ExternalDeleted { doc_id: cur, .. }
                    ) if *cur != doc_id
                );
            if can_replace_banner {
                match ext_kind {
                    ExternalChangeKind::Modified => {
                        self.document_banner = Some(DocumentBanner::ExternalModified {
                            doc_id,
                            path: ext_path,
                            diff_headline: None,
                        });
                    }
                    ExternalChangeKind::DeletedOrRenamed => {
                        self.document_banner = Some(DocumentBanner::ExternalDeleted {
                            doc_id,
                            path: ext_path,
                        });
                    }
                    ExternalChangeKind::None => {}
                }
            }
        }
        self.record_recent_file(doc_id, window, cx);
        cx.notify();
    }

    pub fn save_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active_id) = self.tab_strip.active_id() else {
            self.report_warning(
                pinara_core::tr!("workbench.interaction.status_no_open_doc_to_save").to_string(),
            );
            cx.notify();
            return;
        };
        if self.settings_ui.config.format_on_save && !self.ssh.files.contains_key(&active_id) {
            self.format_document_for_id(active_id, true, false, window, cx);
        } else {
            self.save_document(active_id, false, window, cx);
        }
    }

    pub fn save_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dirty_ids = self.tab_strip.dirty_tab_ids();
        if dirty_ids.is_empty() {
            self.report_success(
                pinara_core::tr!("workbench.interaction.status_all_docs_saved").to_string(),
            );
            cx.notify();
            return;
        }
        for doc_id in dirty_ids {
            self.save_document(doc_id, false, window, cx);
        }
    }

    pub fn save_document(
        &mut self,
        doc_id: DocumentId,
        close_after_save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_document_with_options(doc_id, false, close_after_save, window, cx);
    }

    pub fn save_document_force_overwrite(
        &mut self,
        doc_id: DocumentId,
        close_after_save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.document_banner = None;
        self.save_document_with_options(doc_id, true, close_after_save, window, cx);
    }

    fn normalized_save_snapshot(
        tab: &mut OpenTab,
        config: &AppSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (String, u64) {
        let text = tab.editor.snapshot_text(cx);
        if tab.is_readonly() {
            return (text, tab.meta.version);
        }
        let normalized = normalize_text_for_save(
            &text,
            config.trim_trailing_whitespace,
            config.insert_final_newline,
        );
        if normalized == text {
            return (text, tab.meta.version);
        }
        tab.normalizing_for_save = true;
        tab.editor
            .apply_formatted_text(normalized.clone(), window, cx);
        // replace_all queues one InputEvent::Change, advancing the saved buffer's version.
        (normalized, tab.meta.version.saturating_add(1))
    }

    fn save_document_with_options(
        &mut self,
        doc_id: DocumentId,
        force_overwrite: bool,
        close_after_save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SaveStart {
        let Some(is_untitled) = self.tabs.get(&doc_id).map(|tab| tab.meta.is_untitled) else {
            self.report_warning(
                pinara_core::tr!("workbench.interaction.status_doc_closed").to_string(),
            );
            return SaveStart::Blocked;
        };
        if is_untitled {
            if self
                .tabs
                .get(&doc_id)
                .is_some_and(|tab| tab.editor.is_composing(cx))
            {
                self.report_warning(
                    pinara_core::tr!("workbench.interaction.status_save_blocked_ime").to_string(),
                );
                cx.notify();
                return SaveStart::Blocked;
            }
            if self.tabs.get(&doc_id).is_some_and(|tab| tab.is_saving) {
                return SaveStart::AlreadyRunning;
            }
            if self.ssh.files.contains_key(&doc_id) {
                return self.save_ssh_file(doc_id, close_after_save, window, cx);
            }
            self.enqueue_or_prompt_save_as(doc_id, None, close_after_save, window, cx);
            return SaveStart::Prompted;
        }
        if self
            .tabs
            .get(&doc_id)
            .is_some_and(|tab| self.tree_path_is_mutating(&tab.meta.path))
        {
            self.report_warning(
                pinara_core::tr!("workbench.interaction.status_save_blocked_path_mutating")
                    .to_string(),
            );
            cx.notify();
            return SaveStart::Blocked;
        }
        let Some(tab) = self.tabs.get_mut(&doc_id) else {
            self.report_warning(
                pinara_core::tr!("workbench.interaction.status_doc_closed").to_string(),
            );
            return SaveStart::Blocked;
        };
        if tab.editor.is_composing(cx) {
            self.report_warning(
                pinara_core::tr!("workbench.interaction.status_save_blocked_ime").to_string(),
            );
            cx.notify();
            return SaveStart::Blocked;
        }
        if tab.is_saving {
            return SaveStart::AlreadyRunning;
        }

        let (snapshot, save_version) =
            Self::normalized_save_snapshot(tab, &self.settings_ui.config, window, cx);
        let path = tab.meta.path.clone();
        let encoding = tab.meta.encoding;
        let line_ending = tab.meta.line_ending;
        let expected_fp = (!force_overwrite).then(|| tab.meta.disk_fingerprint.clone());
        tab.is_saving = true;
        tab.pending_reload = None;

        self.status_notice = pinara_core::tr!(
            "workbench.interaction.status_saving_atomic",
            version = save_version,
            encoding = encoding.label(),
            line_ending = line_ending.label(),
            path = path.display()
        );
        cx.notify();

        let handle = self.runtime.handle();
        let watcher_for_save = self.file_watcher.clone();
        if let Some(watcher) = &watcher_for_save {
            watcher.begin_self_write(path.clone());
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.spawn(async move {
            let res = save_document_atomic(
                &path,
                expected_fp.as_ref(),
                &snapshot,
                encoding,
                line_ending,
            )
            .await;
            if let Some(watcher) = &watcher_for_save {
                watcher.finish_self_write(
                    path.clone(),
                    res.as_ref().ok().map(|r| r.fingerprint.clone()),
                );
            }
            let _ = tx.send((doc_id, save_version, encoding, res));
        });

        let io_id = self.alloc_io_task_id();
        let task = cx.spawn_in(window, async move |this, window| {
            let Ok((saved_doc_id, saved_version, saved_encoding, result)) = rx.await else {
                let _ = this.update_in(window, |this, window, cx| {
                    this.io_tasks.remove(&io_id);
                    if let Some(tab) = this.tabs.get_mut(&doc_id) {
                        tab.is_saving = false;
                    }
                    this.pending_window_close_after_saves = false;
                    let msg =
                        pinara_core::tr!("workbench.workflow.err_save_channel_closed").to_string();
                    this.report_error(msg.clone());
                    this.push_log(msg);
                    this.on_document_save_settled_for_build(doc_id, true, window, cx);
                    cx.notify();
                });
                return;
            };
            let _ = this.update_in(window, |this, window, cx| {
                this.io_tasks.remove(&io_id);
                let mut should_close = false;
                let mut save_failed = false;
                let mut log_msg = None;

                if let Some(tab) = this.tabs.get_mut(&saved_doc_id) {
                    tab.is_saving = false;
                    match result {
                        Ok(save_res) => {
                            let changed = tab.meta.disk_fingerprint != save_res.fingerprint;
                            let is_clean = tab.meta.record_save_completed_with_metadata(
                                saved_version,
                                save_res.fingerprint,
                                save_res.disk_metadata,
                            );
                            this.tab_strip.set_dirty(saved_doc_id, tab.meta.is_dirty());
                            if this.document_banner.as_ref().is_some_and(|banner| {
                                banner.belongs_to(saved_doc_id, &tab.meta.path)
                            }) {
                                this.document_banner = None;
                            }
                            let is_composing_now = tab.editor.is_composing(cx);
                            this.lsp_state.service.save_document(
                                saved_doc_id,
                                saved_version,
                                is_composing_now,
                            );
                            let path_disp = tab.meta.path.display().to_string();
                            let enc_lbl = tab.meta.encoding.label();
                            let eol = tab.meta.line_ending.label();
                            let byte_len = tab.meta.disk_fingerprint.byte_len;
                            let cur_ver = tab.meta.version;
                            this.report_success(if is_clean {
                                pinara_core::tr!(
                                    "workbench.interaction.status_saved_file",
                                    path = &path_disp,
                                    version = saved_version,
                                    encoding = enc_lbl,
                                    line_ending = eol,
                                    bytes = byte_len
                                )
                            } else {
                                pinara_core::tr!(
                                    "workbench.interaction.status_saved_stale_snapshot",
                                    version = saved_version,
                                    current_version = cur_ver
                                )
                            });
                            log_msg = Some(pinara_core::tr!(
                                "workbench.interaction.log_saved_atomic",
                                path = &path_disp,
                                version = saved_version,
                                encoding = enc_lbl,
                                line_ending = eol
                            ));
                            if changed {
                                this.mark_document_changed(&save_res.path);
                            }
                            this.persist_editor_session(cx);
                            if close_after_save && is_clean {
                                should_close = true;
                            } else if !is_clean {
                                this.schedule_delayed_save(saved_doc_id, window, cx);
                            }
                        }
                        Err(PinaraError::LossyEncoding {
                            offending_char,
                            line,
                            column,
                            ..
                        }) => {
                            save_failed = true;
                            this.document_banner = Some(DocumentBanner::LossyEncoding {
                                doc_id: saved_doc_id,
                                target_path: None,
                                encoding: saved_encoding,
                                offending_char,
                                line,
                                column,
                                close_after_save,
                            });
                            this.status_notice = pinara_core::tr!(
                                "workbench.interaction.status_save_blocked_lossy",
                                line = line,
                                column = column,
                                ch = offending_char,
                                encoding = saved_encoding.label()
                            );
                            log_msg = Some(pinara_core::tr!(
                                "workbench.interaction.log_save_blocked_lossy",
                                ch = offending_char,
                                line = line,
                                column = column,
                                encoding = saved_encoding.label()
                            ));
                        }
                        Err(PinaraError::MixedLineEndingsRequiresChoice) => {
                            save_failed = true;
                            this.document_banner = Some(DocumentBanner::MixedLineEnding {
                                doc_id: saved_doc_id,
                                target_path: None,
                                target_encoding: saved_encoding,
                                close_after_save,
                            });
                            this.status_notice = pinara_core::tr!(
                                "workbench.interaction.status_save_blocked_mixed_eol"
                            )
                            .to_string();
                            log_msg = Some(
                                pinara_core::tr!(
                                    "workbench.interaction.log_save_blocked_mixed_eol"
                                )
                                .to_string(),
                            );
                        }
                        Err(PinaraError::ExternalFileModified { path }) => {
                            save_failed = true;
                            this.document_banner = Some(
                                if tab.meta.external_change_kind
                                    == ExternalChangeKind::DeletedOrRenamed
                                {
                                    DocumentBanner::ExternalDeleted {
                                        doc_id: saved_doc_id,
                                        path: path.clone(),
                                    }
                                } else {
                                    tab.meta.mark_external_change(ExternalChangeKind::Modified);
                                    DocumentBanner::ExternalConflict {
                                        doc_id: saved_doc_id,
                                        path: path.clone(),
                                        close_after_save,
                                    }
                                },
                            );
                            this.status_notice = pinara_core::tr!(
                                "workbench.interaction.status_save_conflict_external",
                                path = path.display()
                            );
                            log_msg = Some(pinara_core::tr!(
                                "workbench.interaction.log_save_conflict_external",
                                path = path.display()
                            ));
                        }
                        Err(err) => {
                            save_failed = true;
                            this.report_error(pinara_core::tr!(
                                "workbench.interaction.status_save_failed",
                                err = &err
                            ));
                            log_msg = Some(pinara_core::tr!(
                                "workbench.interaction.log_save_failed",
                                err = &err
                            ));
                        }
                    }
                }

                if save_failed {
                    this.pending_window_close_after_saves = false;
                }
                if let Some(msg) = log_msg {
                    this.push_log(msg);
                }
                if should_close {
                    this.force_close_tab(saved_doc_id, window, cx);
                }
                this.on_document_save_settled_for_build(saved_doc_id, save_failed, window, cx);
                if !save_failed && this.settings_ui.config.git_enabled {
                    this.refresh_git_status(window, cx);
                }
                this.maybe_finalize_pending_window_close(window, cx);
                cx.notify();
            });
        });
        self.io_tasks.insert(io_id, task);
        SaveStart::Started
    }

    fn save_as_target_available(&mut self, doc_id: DocumentId, path: &Path) -> bool {
        let key = FilePathKey::from_path(path);
        if self.tree_path_is_mutating(path)
            || self.tabs.get(&doc_id).is_some_and(|tab| {
                !tab.meta.is_untitled && self.tree_path_is_mutating(&tab.meta.path)
            })
        {
            self.report_warning(
                pinara_core::tr!("workbench.interaction.status_save_as_blocked_path_mutating")
                    .to_string(),
            );
        } else if let Some(conflict_id) = self.tab_strip.find_by_path(path)
            && conflict_id != doc_id
        {
            let err = PinaraError::PathAlreadyOpenInAnotherTab {
                path: path.to_owned(),
                existing_doc_id: conflict_id.0,
            };
            self.report_error(pinara_core::tr!(
                "workbench.interaction.status_save_as_failed",
                err = &err
            ));
            self.push_log(pinara_core::tr!(
                "workbench.interaction.log_error_message",
                msg = &err
            ));
        } else if self.pending_opens.contains_key(&key) || self.save_as_targets.contains(&key) {
            self.report_warning(
                pinara_core::tr!("workbench.interaction.status_wait_for_file_ops").to_string(),
            );
        } else {
            return true;
        }
        false
    }

    /// Saves `doc_id` atomically to `options.target_path` (Save As), preserving stable `DocumentId`
    /// and undo history while updating tab path, disambiguation, and syntax highlighting.
    fn save_document_as(
        &mut self,
        doc_id: DocumentId,
        options: SaveAsOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SaveStart {
        self.save_document_as_checked(doc_id, options, None, window, cx)
    }

    fn save_document_as_checked(
        &mut self,
        doc_id: DocumentId,
        options: SaveAsOptions,
        retry: Option<SaveCondition>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SaveStart {
        if !self.save_as_target_available(doc_id, &options.target_path)
            || !self.tabs.contains_key(&doc_id)
            || self.tabs[&doc_id].is_saving
        {
            self.cancel_save_as_close(options.close_after_save);
            cx.notify();
            return SaveStart::Blocked;
        }
        let tab = self.tabs.get_mut(&doc_id).unwrap();
        tab.is_saving = true;
        tab.pending_reload = None;
        let path = options.target_path.clone();
        let original = (!tab.meta.is_untitled)
            .then(|| (tab.meta.path_key.clone(), tab.meta.disk_fingerprint.clone()));
        let pending = self.pending_opens.clone();
        let resolve = self.runtime.handle().spawn(async move {
            let target = resolve_save_target(&path).await?;
            let key = FilePathKey::from_path(&target);
            let condition = match retry {
                Some(_) if key != FilePathKey::from_path(&path) => {
                    return Err(PinaraError::ExternalFileModified { path });
                }
                Some(previous) => previous,
                None => match original {
                    Some((source, fp)) if source == key => SaveCondition::Unchanged(fp),
                    _ => SaveCondition::capture(&target).await?,
                },
            };
            for (raw, path) in pending {
                if FilePathKey::from_path(
                    &pinara_engine::workspace::normalize_existing_path(&path).await,
                ) == key
                {
                    return Ok::<_, PinaraError>((target, condition, Some(raw)));
                }
            }
            Ok((target, condition, None))
        });
        let io_id = self.alloc_io_task_id();
        let task = cx.spawn_in(window, async move |this, window| {
            let resolved = resolve.await;
            let _ = this.update_in(window, |this, window, cx| {
                this.io_tasks.remove(&io_id);
                let Some(tab) = this.tabs.get_mut(&doc_id) else {
                    return;
                };
                tab.is_saving = false;
                match resolved {
                    Ok(Ok((target, condition, pending))) => {
                        if tab.editor.is_composing(cx) {
                            this.report_warning(
                                pinara_core::tr!(
                                    "workbench.interaction.status_save_as_blocked_ime"
                                )
                                .to_string(),
                            );
                        } else if pending.is_some_and(|key| this.pending_opens.contains_key(&key)) {
                            this.report_warning(
                                pinara_core::tr!("workbench.interaction.status_wait_for_file_ops")
                                    .to_string(),
                            );
                        } else if this.save_as_target_available(doc_id, &target) {
                            this.write_resolved_save_as(
                                doc_id,
                                SaveAsOptions {
                                    target_path: target,
                                    ..options
                                },
                                condition,
                                window,
                                cx,
                            );
                            return;
                        }
                    }
                    Ok(Err(err)) => {
                        this.report_error(pinara_core::tr!(
                            "workbench.interaction.status_save_as_failed",
                            err = &err
                        ));
                        this.push_log(pinara_core::tr!(
                            "workbench.interaction.log_save_as_failed",
                            err = &err
                        ));
                    }
                    Err(_) => {
                        this.report_error(
                            pinara_core::tr!("workbench.workflow.err_save_channel_closed")
                                .to_string(),
                        );
                    }
                }
                this.cancel_save_as_close(options.close_after_save);
                this.on_document_save_settled_for_build(doc_id, true, window, cx);
                cx.notify();
            });
        });
        self.io_tasks.insert(io_id, task);
        cx.notify();
        SaveStart::Started
    }

    fn cancel_save_as_close(&mut self, close_after_save: bool) {
        if close_after_save || self.pending_window_close_after_saves {
            self.pending_window_close_after_saves = false;
            self.pending_save_as_queue.clear();
        }
    }

    fn write_resolved_save_as(
        &mut self,
        doc_id: DocumentId,
        options: SaveAsOptions,
        condition: SaveCondition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let SaveAsOptions {
            target_path,
            encoding: target_encoding,
            line_ending: target_line_ending,
            close_after_save,
        } = options;
        let target_key = FilePathKey::from_path(&target_path);
        self.save_as_targets.insert(target_key.clone());
        let tab = self.tabs.get_mut(&doc_id).expect("checked save target");

        let (snapshot, save_version) =
            Self::normalized_save_snapshot(tab, &self.settings_ui.config, window, cx);
        let was_untitled = tab.meta.is_untitled;
        let encoding = target_encoding.unwrap_or(tab.meta.encoding);
        let line_ending = target_line_ending.unwrap_or(tab.meta.line_ending);
        tab.is_saving = true;
        tab.pending_reload = None;

        self.status_notice = if was_untitled {
            pinara_core::tr!(
                "workbench.interaction.status_saving_untitled_bg",
                encoding = encoding.label(),
                line_ending = line_ending.label(),
                path = target_path.display()
            )
        } else {
            pinara_core::tr!(
                "workbench.interaction.status_saving_as_bg",
                encoding = encoding.label(),
                line_ending = line_ending.label(),
                path = target_path.display()
            )
        };
        cx.notify();

        let handle = self.runtime.handle();
        let watcher_for_save = self.file_watcher.clone();
        if let Some(watcher) = &watcher_for_save {
            watcher.begin_self_write(target_path.clone());
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        let req_target = target_path.clone();
        handle.spawn(async move {
            let res = save_document_checked(
                &req_target,
                condition.clone(),
                &snapshot,
                encoding,
                line_ending,
            )
            .await;
            if let Some(watcher) = &watcher_for_save {
                let finish_path = res
                    .as_ref()
                    .map(|r| r.path.clone())
                    .unwrap_or_else(|_| req_target.clone());
                watcher.finish_self_write(
                    finish_path,
                    res.as_ref().ok().map(|r| r.fingerprint.clone()),
                );
            }
            let _ = tx.send((
                doc_id,
                save_version,
                (req_target, condition),
                encoding,
                line_ending,
                res,
            ));
        });

        let io_id = self.alloc_io_task_id();
        let task = cx.spawn_in(window, async move |this, window| {
            let Ok((saved_doc_id, saved_version, req_target, enc, eol, result)) = rx.await else {
                let _ = this.update_in(window, |this, window, cx| {
                    this.io_tasks.remove(&io_id);
                    this.save_as_targets.remove(&target_key);
                    if let Some(tab) = this.tabs.get_mut(&doc_id) {
                        tab.is_saving = false;
                    }
                    this.pending_window_close_after_saves = false;
                    let msg =
                        pinara_core::tr!("workbench.workflow.err_save_channel_closed").to_string();
                    this.report_error(msg.clone());
                    this.push_log(msg);
                    this.on_document_save_settled_for_build(doc_id, true, window, cx);
                    cx.notify();
                });
                return;
            };
            let _ = this.update_in(window, |this, window, cx| {
                this.io_tasks.remove(&io_id);
                this.save_as_targets.remove(&target_key);
                let mut should_close = false;
                let mut should_refresh_workspace = false;
                let mut old_path_to_cleanup: Option<PathBuf> = None;
                let mut new_path_to_watch: Option<(PathBuf, pinara_core::DiskFingerprint)> = None;
                let mut save_failed = false;
                let mut log_msg = None;

                if let Some(tab) = this.tabs.get_mut(&saved_doc_id) {
                    tab.is_saving = false;
                    let result = result.and_then(|saved| {
                        this.tab_strip
                            .update_path(saved_doc_id, saved.path.clone())
                            .map_err(|existing| PinaraError::PathAlreadyOpenInAnotherTab {
                                path: saved.path.clone(),
                                existing_doc_id: existing.0,
                            })?;
                        Ok(saved)
                    });
                    match result {
                        Ok(save_res) => {
                            let was_untitled = tab.meta.is_untitled;
                            let prev_path = tab.meta.path.clone();
                            let prev_key = tab.meta.path_key.clone();
                            let new_path = save_res.path.clone();
                            let new_fp = save_res.fingerprint.clone();
                            let changed = was_untitled
                                || FilePathKey::from_path(&new_path) != prev_key
                                || tab.meta.disk_fingerprint != new_fp;
                            let is_clean = tab.meta.record_save_as_completed(
                                saved_version,
                                new_path.clone(),
                                enc,
                                eol,
                                save_res.fingerprint,
                                save_res.disk_metadata,
                            );
                            if was_untitled {
                                this.ssh.files.remove(&saved_doc_id);
                                tab.set_comparison(None);
                                new_path_to_watch = Some((new_path.clone(), new_fp));
                            } else if prev_key != tab.meta.path_key {
                                tab.set_comparison(None);
                                old_path_to_cleanup = Some(prev_path);
                                new_path_to_watch = Some((new_path.clone(), new_fp));
                            }
                            this.tab_strip.set_dirty(saved_doc_id, tab.meta.is_dirty());
                            tab.editor.set_language_from_path(Some(&new_path), cx);
                            if this.document_banner.as_ref().is_some_and(|banner| {
                                banner.belongs_to(saved_doc_id, &tab.meta.path)
                            }) {
                                this.document_banner = None;
                            }
                            let latest_text = tab.editor.snapshot_text(cx);
                            let is_composing_now = tab.editor.is_composing(cx);
                            this.lsp_state.service.update_document_identity(
                                saved_doc_id,
                                new_path.clone(),
                                enc,
                                tab.meta.version,
                                latest_text,
                                None,
                            );
                            this.lsp_state.service.save_document(
                                saved_doc_id,
                                saved_version,
                                is_composing_now,
                            );

                            let byte_len = tab.meta.disk_fingerprint.byte_len;
                            let cur_ver = tab.meta.version;
                            if let Some(previous) = &old_path_to_cleanup {
                                this.invalidate_code_graph(previous, cx);
                            }
                            this.invalidate_code_graph(&new_path, cx);
                            let lsp_note = enc
                                .lsp_compatibility_note()
                                .map(|n| format!(" | {n}"))
                                .unwrap_or_default();
                            this.report_success(match (was_untitled, is_clean) {
                                (true, true) => pinara_core::tr!(
                                    "workbench.interaction.status_saved_untitled_file",
                                    path = new_path.display(),
                                    version = saved_version,
                                    encoding = enc.label(),
                                    line_ending = eol.label(),
                                    bytes = byte_len,
                                    lsp_note = &lsp_note
                                ),
                                (false, true) => pinara_core::tr!(
                                    "workbench.interaction.status_saved_as_file",
                                    path = new_path.display(),
                                    version = saved_version,
                                    encoding = enc.label(),
                                    line_ending = eol.label(),
                                    bytes = byte_len,
                                    lsp_note = &lsp_note
                                ),
                                (true, false) => pinara_core::tr!(
                                    "workbench.interaction.status_saved_untitled_stale",
                                    path = new_path.display(),
                                    version = saved_version,
                                    current_version = cur_ver
                                ),
                                (false, false) => pinara_core::tr!(
                                    "workbench.interaction.status_saved_as_stale",
                                    path = new_path.display(),
                                    version = saved_version,
                                    current_version = cur_ver
                                ),
                            });
                            log_msg = Some(if was_untitled {
                                pinara_core::tr!(
                                    "workbench.interaction.log_saved_untitled_file",
                                    path = new_path.display(),
                                    doc_id = saved_doc_id.0,
                                    encoding = enc.label(),
                                    line_ending = eol.label()
                                )
                            } else {
                                pinara_core::tr!(
                                    "workbench.interaction.log_saved_as_file",
                                    path = new_path.display(),
                                    doc_id = saved_doc_id.0,
                                    encoding = enc.label(),
                                    line_ending = eol.label()
                                )
                            });
                            if this.is_path_in_workspace(&new_path) {
                                should_refresh_workspace = true;
                            }
                            this.breadcrumb_picker.invalidate_cache();
                            if changed {
                                this.mark_document_changed(&new_path);
                            }
                            this.record_recent_file(saved_doc_id, window, cx);
                            if this.workspace.is_none() {
                                this.reconcile_lsp_session(false, cx);
                            }
                            if close_after_save && is_clean {
                                should_close = true;
                            } else if !is_clean {
                                this.schedule_delayed_save(saved_doc_id, window, cx);
                            }
                        }
                        Err(PinaraError::LossyEncoding {
                            offending_char,
                            line,
                            column,
                            ..
                        }) => {
                            save_failed = true;
                            this.document_banner = Some(DocumentBanner::LossyEncoding {
                                doc_id: saved_doc_id,
                                target_path: Some(req_target),
                                encoding: enc,
                                offending_char,
                                line,
                                column,
                                close_after_save,
                            });
                            this.status_notice = pinara_core::tr!(
                                "workbench.interaction.status_save_as_blocked_lossy",
                                line = line,
                                column = column,
                                ch = offending_char,
                                encoding = enc.label()
                            );
                            log_msg = Some(pinara_core::tr!(
                                "workbench.interaction.log_save_as_blocked_lossy",
                                ch = offending_char,
                                line = line,
                                column = column,
                                encoding = enc.label()
                            ));
                        }
                        Err(PinaraError::MixedLineEndingsRequiresChoice) => {
                            save_failed = true;
                            this.document_banner = Some(DocumentBanner::MixedLineEnding {
                                doc_id: saved_doc_id,
                                target_path: Some(req_target),
                                target_encoding: enc,
                                close_after_save,
                            });
                            this.status_notice = pinara_core::tr!(
                                "workbench.interaction.status_save_as_blocked_mixed_eol"
                            )
                            .to_string();
                            log_msg = Some(
                                pinara_core::tr!(
                                    "workbench.interaction.log_save_as_blocked_mixed_eol"
                                )
                                .to_string(),
                            );
                        }
                        Err(PinaraError::ExternalFileModified { path }) => {
                            save_failed = true;
                            if !tab.meta.is_untitled && tab.meta.path_key == target_key {
                                this.document_banner = Some(
                                    if tab.meta.external_change_kind
                                        == ExternalChangeKind::DeletedOrRenamed
                                    {
                                        DocumentBanner::ExternalDeleted {
                                            doc_id: saved_doc_id,
                                            path: path.clone(),
                                        }
                                    } else {
                                        tab.meta.mark_external_change(ExternalChangeKind::Modified);
                                        DocumentBanner::ExternalConflict {
                                            doc_id: saved_doc_id,
                                            path: path.clone(),
                                            close_after_save,
                                        }
                                    },
                                );
                            }
                            this.report_warning(pinara_core::tr!(
                                "workbench.interaction.status_save_as_conflict_external",
                                path = path.display()
                            ));
                            log_msg = Some(pinara_core::tr!(
                                "workbench.interaction.log_save_as_conflict_external",
                                path = path.display()
                            ));
                        }
                        Err(err) => {
                            save_failed = true;
                            this.report_error(pinara_core::tr!(
                                "workbench.interaction.status_save_as_failed",
                                err = &err
                            ));
                            log_msg = Some(pinara_core::tr!(
                                "workbench.interaction.log_save_as_failed",
                                err = &err
                            ));
                        }
                    }
                }

                if save_failed {
                    this.pending_window_close_after_saves = false;
                }
                if let Some(old_path) = old_path_to_cleanup
                    && let Some(watcher) = &this.file_watcher
                {
                    watcher.unwatch_document(old_path);
                }
                if let Some((new_path, new_fp)) = new_path_to_watch
                    && let Some(watcher) = &this.file_watcher
                {
                    watcher.watch_document(new_path, new_fp);
                }
                if let Some(msg) = log_msg {
                    this.push_log(msg);
                }
                if should_refresh_workspace {
                    this.refresh_workspace(window, cx);
                }
                this.apply_diagnostics_to_tab(saved_doc_id, cx);
                this.sync_tree_selection_to_active_tab(cx);
                if should_close {
                    this.force_close_tab(saved_doc_id, window, cx);
                }
                this.on_document_save_settled_for_build(saved_doc_id, save_failed, window, cx);
                this.maybe_finalize_pending_window_close(window, cx);
                cx.notify();
            });
        });
        self.io_tasks.insert(io_id, task);
    }

    fn enqueue_or_prompt_save_as(
        &mut self,
        doc_id: DocumentId,
        override_encoding: Option<TextEncoding>,
        close_after_save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.save_as_prompt_open {
            if !self
                .pending_save_as_queue
                .iter()
                .any(|(queued_id, _, _)| *queued_id == doc_id)
            {
                self.pending_save_as_queue
                    .push_back((doc_id, override_encoding, close_after_save));
            }
            return;
        }
        self.prompt_save_as_for_tab(doc_id, override_encoding, close_after_save, window, cx);
    }

    fn pump_pending_save_as_queue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.save_as_prompt_open {
            return;
        }
        while let Some((doc_id, override_encoding, close_after_save)) =
            self.pending_save_as_queue.pop_front()
        {
            if self.tabs.contains_key(&doc_id) {
                self.prompt_save_as_for_tab(
                    doc_id,
                    override_encoding,
                    close_after_save,
                    window,
                    cx,
                );
                return;
            }
        }
        self.maybe_finalize_pending_window_close(window, cx);
    }

    pub fn prompt_save_as_for_tab(
        &mut self,
        doc_id: DocumentId,
        override_encoding: Option<TextEncoding>,
        close_after_save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(&doc_id) else {
            return;
        };
        let is_untitled = tab.meta.is_untitled;
        let suggested_dir = if is_untitled {
            self.workspace
                .as_ref()
                .map(|w| w.root_path.clone())
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
        } else {
            tab.meta
                .path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(PathBuf::from)
                .or_else(|| self.workspace.as_ref().map(|w| w.root_path.clone()))
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
        };
        let suggested_name = if let Some(file) = self.ssh.files.get(&doc_id) {
            file.path.rsplit('/').next().map(str::to_owned)
        } else if is_untitled {
            Some(suggested_save_name_for_untitled(
                &tab.meta.display_name(),
                tab.editor.language_id(),
            ))
        } else {
            tab.meta
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .map(ToOwned::to_owned)
        };
        if is_untitled && self.tab_strip.active_id() != Some(doc_id) {
            self.activate_tab(doc_id, window, cx);
        }

        self.save_as_prompt_open = true;
        let prompt = cx.prompt_for_new_path(&suggested_dir, suggested_name.as_deref());
        let view = cx.entity();
        cx.spawn_in(window, async move |_, window| {
            let chosen = prompt.await.ok().and_then(|res| res.ok()).flatten();
            let _ = window.update(|window, cx| {
                view.update(cx, |this, cx| {
                    this.save_as_prompt_open = false;
                    if let Some(target_path) = chosen {
                        this.save_document_as(
                            doc_id,
                            SaveAsOptions {
                                target_path,
                                encoding: override_encoding,
                                line_ending: None,
                                close_after_save,
                            },
                            window,
                            cx,
                        );
                        this.pump_pending_save_as_queue(window, cx);
                    } else {
                        this.cancel_save_as_close(close_after_save);
                        this.report_info(
                            pinara_core::tr!("workbench.interaction.status_save_cancelled")
                                .to_string(),
                        );
                        cx.notify();
                        this.pump_pending_save_as_queue(window, cx);
                    }
                });
            });
        })
        .detach();
    }

    /// Requests closing a single tab. Clean tabs close immediately; dirty tabs prompt confirmation
    /// so unsaved modifications are never silently discarded.
    pub fn request_close_tab(
        &mut self,
        doc_id: DocumentId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request_close_tabs(vec![doc_id], window, cx);
    }

    pub fn request_close_tabs(
        &mut self,
        tab_ids: Vec<DocumentId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut clean_ids = Vec::new();
        let mut dirty_ids = Vec::new();
        let mut dirty_names = Vec::new();

        for id in tab_ids {
            if let Some(tab) = self.tabs.get(&id) {
                if tab.meta.is_dirty() {
                    dirty_ids.push(id);
                    let name = tab
                        .meta
                        .path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| tab.meta.path.display().to_string());
                    dirty_names.push(name);
                } else {
                    clean_ids.push(id);
                }
            }
        }

        for id in clean_ids {
            self.force_close_tab(id, window, cx);
        }

        if !dirty_ids.is_empty() {
            if !self.settings_ui.config.confirm_close_dirty
                && !dirty_ids
                    .iter()
                    .any(|id| self.needs_close_confirmation(&self.tabs[id]))
            {
                for id in dirty_ids {
                    self.force_close_tab(id, window, cx);
                }
                return;
            }
            let first_dirty = dirty_ids[0];
            self.activate_tab(first_dirty, window, cx);
            self.status_notice = pinara_core::tr!(
                "workbench.interaction.status_confirm_close_dirty",
                files = dirty_names.join(pinara_core::tr!("workbench.interaction.list_separator"))
            );
            self.exit_drafts.cancel();
            self.pending_close = Some(PendingCloseAction::Close(PendingCloseConfirm {
                tab_ids: dirty_ids,
                dirty_names,
                close_window_after: false,
            }));
            cx.notify();
        }
    }

    fn force_close_tab(&mut self, doc_id: DocumentId, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.get(&doc_id).is_some_and(|tab| tab.is_saving) {
            self.report_warning(pinara_core::tr!("workbench.panes.wait_for_save").into());
            cx.notify();
            return;
        }
        if self.tab_strip.index_of(doc_id).is_none() {
            return;
        }
        let was_active = self.tab_strip.active_id() == Some(doc_id);
        let next_pane_tab = self.pane_tab_closing(doc_id);
        if let Some(removed) = self.tab_strip.remove(doc_id) {
            if was_active && let Some(next) = next_pane_tab {
                self.tab_strip.set_active(next);
            }
            let format = self.format_tasks.remove(&doc_id);
            self.pending_save_as_queue
                .retain(|(queued_id, _, _)| *queued_id != doc_id);
            self.close_graph_document(doc_id, cx);
            self.tabs.remove(&doc_id);
            self.ssh.files.remove(&doc_id);
            if let Some(format) = format {
                format.cancel.cancel();
                self.on_document_save_settled_for_build(doc_id, false, window, cx);
            }
            if !removed.is_untitled {
                self.lsp_state.service.close_document(doc_id);
                if self.workspace.is_none()
                    && pinara_core::lsp_language_id_for_path(&removed.path).is_some()
                {
                    self.reconcile_lsp_session(false, cx);
                }
                if let Some(watcher) = &self.file_watcher {
                    watcher.unwatch_document(removed.path.clone());
                }
                self.last_closed_path = Some(removed.path.clone());
            }
            self.report_info(pinara_core::tr!(
                "workbench.interaction.status_closed_file",
                path = removed.path.display()
            ));
            self.push_log(pinara_core::tr!(
                "workbench.interaction.log_closed_file",
                path = removed.path.display()
            ));

            if let Some(next_active) = self.tab_strip.active_id() {
                self.activate_tab(next_active, window, cx);
            } else if !self.settings_ui.open && !self.is_quick_open() {
                self.workbench_focus.focus(window, cx);
            }
            cx.notify();
        }
    }

    pub fn confirm_save_and_close_pending(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.exit_drafts.cancel();
        let Some(PendingCloseAction::Close(pending)) = self.pending_close.take() else {
            return;
        };
        if pending.close_window_after {
            self.pending_window_close_after_saves = true;
        }
        for id in pending.tab_ids {
            self.save_document(id, true, window, cx);
        }
        self.maybe_finalize_pending_window_close(window, cx);
        cx.notify();
    }

    pub fn confirm_discard_and_close_pending(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.exit_drafts.cancel();
        let Some(PendingCloseAction::Close(pending)) = self.pending_close.take() else {
            return;
        };
        for id in pending.tab_ids {
            self.force_close_tab(id, window, cx);
        }
        if pending.close_window_after {
            self.finalize_window_close(window, cx);
        }
        cx.notify();
    }

    pub fn cancel_pending_close(&mut self, cx: &mut Context<Self>) {
        self.exit_drafts.cancel();
        if let Some(pending) = self.pending_close.take() {
            self.status_notice = match pending {
                PendingCloseAction::Close(_) => {
                    self.pending_window_close_after_saves = false;
                    pinara_core::tr!("workbench.interaction.status_close_cancelled")
                }
                PendingCloseAction::Delete { .. } => {
                    pinara_core::tr!("workbench.interaction.status_delete_cancelled")
                }
            }
            .to_string();
            cx.notify();
        }
    }

    pub fn close_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(active_id) = self.tab_strip.active_id() {
            self.request_close_tab(active_id, window, cx);
        }
    }

    pub fn reopen_last_or_reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(active_id) = self.tab_strip.active_id()
            && let Some(tab) = self.tabs.get(&active_id)
        {
            if tab.meta.is_untitled {
                self.report_warning(
                    pinara_core::tr!("workbench.interaction.status_untitled_cannot_reload")
                        .to_string(),
                );
                cx.notify();
                return;
            }
            self.reopen_tab_with_encoding(active_id, tab.meta.encoding, false, window, cx);
            return;
        }

        if let Some(path) = self.last_closed_path.clone() {
            self.open_path(path, window, cx);
        } else {
            self.report_warning(
                pinara_core::tr!("workbench.interaction.status_no_file_to_reopen").to_string(),
            );
            cx.notify();
        }
    }

    pub fn set_tab_line_ending(
        &mut self,
        doc_id: DocumentId,
        ending: LineEnding,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.get(&doc_id).is_some_and(|tab| tab.is_saving) {
            self.report_warning(pinara_core::tr!("workbench.panes.wait_for_save").into());
            cx.notify();
            return;
        }
        if let Some(tab) = self.tabs.get_mut(&doc_id)
            && tab.meta.line_ending != ending
            && !tab.is_readonly()
            && !tab.editor.is_composing(cx)
        {
            tab.meta.line_ending = ending;
            tab.meta.mark_edited();
            self.pending_window_close_after_saves = false;
            self.tab_strip.set_dirty(doc_id, tab.meta.is_dirty());
            self.promote_pane_preview(doc_id);
            self.report_success(pinara_core::tr!(
                "workbench.interaction.status_line_ending_changed",
                line_ending = ending.label()
            ));
            cx.notify();
        }
    }

    // ---- E-04: External File Watching, Diff Comparison & Close Guard ----

    /// Compares an open document's live buffer against its current on-disk content asynchronously.
    pub fn compare_tab_with_disk(
        &mut self,
        doc_id: DocumentId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let io_id = self.alloc_io_task_id();
        let Some(tab) = self.tabs.get_mut(&doc_id) else {
            return;
        };
        if tab.meta.is_untitled {
            self.report_warning(
                pinara_core::tr!("workbench.interaction.status_untitled_cannot_compare_disk")
                    .to_string(),
            );
            cx.notify();
            return;
        }
        tab.pending_comparison = Some(io_id);
        let path = tab.meta.path.clone();
        let encoding = tab.meta.encoding;
        let buffer_text = tab.editor.snapshot_text(cx);
        let label = pinara_core::tr!("workbench.interaction.diff_label_buffer_vs_disk");
        let handle = self.runtime.handle();
        let req_path = path.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.spawn(async move {
            let result = read_disk_text_for_comparison(&req_path, encoding)
                .await
                .map(|disk| {
                    let summary = pinara_core::summarize_text_diff(&disk, &buffer_text, 24);
                    (summary, disk)
                });
            let _ = tx.send(result);
        });

        let task = cx.spawn_in(window, async move |this, window| {
            let Ok(res) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, window, cx| {
                this.io_tasks.remove(&io_id);
                let Some(tab) = this.tabs.get_mut(&doc_id) else {
                    return;
                };
                if tab.pending_comparison != Some(io_id) {
                    return;
                }
                tab.pending_comparison = None;
                this.results_tab = Some(ResultsTab::Output);
                match res {
                    Ok((summary, disk)) => {
                        let mut snapshot =
                            EditorAdapter::new_with_text(disk, Some(&path), window, cx);
                        snapshot.apply_settings(&this.settings_ui.config, window, cx);
                        tab.set_comparison(Some((snapshot, label.to_string())));
                        let headline = summary.headline();
                        this.push_log(pinara_core::tr!(
                            "workbench.interaction.log_diff_header",
                            label = label,
                            path = path.display(),
                            headline = &headline
                        ));
                        for line in &summary.preview_lines {
                            this.push_log(format!("  {line}"));
                        }
                        if summary.truncated {
                            this.push_log(pinara_core::tr!(
                                "workbench.interaction.log_diff_truncated"
                            ));
                        }
                        this.report_info(pinara_core::tr!(
                            "workbench.interaction.status_diff_summary",
                            label = label,
                            headline = &headline
                        ));
                        if let Some(DocumentBanner::ExternalModified {
                            doc_id: cur_id,
                            diff_headline,
                            ..
                        }) = &mut this.document_banner
                            && *cur_id == doc_id
                        {
                            *diff_headline = Some(headline);
                        }
                    }
                    Err(err) => {
                        this.report_error(pinara_core::tr!(
                            "workbench.interaction.status_diff_failed",
                            err = &err
                        ));
                        this.push_log(pinara_core::tr!(
                            "workbench.interaction.log_diff_read_disk_failed",
                            err = &err
                        ));
                    }
                }
                cx.notify();
            });
        });
        self.io_tasks.insert(io_id, task);
    }

    fn handle_watch_event(
        &mut self,
        event: WatchEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Rename notifications can arrive before the filesystem completion reaches the UI.
        if self.tree_mutation_paths.len() == 2
            && matches!(
                &event,
                WatchEvent::DocumentExternallyModified { path, .. }
                    | WatchEvent::DocumentExternallyRemoved { path, .. }
                    if self.tree_path_is_mutating(path)
            )
        {
            return;
        }
        if let WatchEvent::DocumentExternallyModified { path, .. }
        | WatchEvent::DocumentExternallyRemoved { path, .. } = &event
        {
            self.invalidate_code_graph(path, cx);
        }
        match event {
            WatchEvent::DocumentExternallyModified {
                path,
                path_key,
                disk_fingerprint,
                disk_metadata,
            } => {
                let Some(doc_id) = self
                    .tabs
                    .iter()
                    .find(|(_, tab)| tab.meta.path_key == path_key)
                    .map(|(id, _)| *id)
                else {
                    return;
                };

                let (is_saving, is_dirty, same_fp, encoding) = {
                    let Some(tab) = self.tabs.get_mut(&doc_id) else {
                        return;
                    };
                    tab.meta.disk_metadata = disk_metadata;
                    tab.pending_reload = None;
                    (
                        tab.is_saving,
                        tab.meta.is_dirty() || tab.editor.is_composing(cx),
                        tab.meta.disk_fingerprint == disk_fingerprint,
                        tab.meta.encoding,
                    )
                };

                if is_saving || same_fp {
                    return;
                }
                self.mark_document_changed(&path);

                if !is_dirty {
                    // Clean document: reload safely without stealing focus from another active tab
                    if let Some(tab) = self.tabs.get_mut(&doc_id) {
                        tab.meta.mark_external_change(ExternalChangeKind::Modified);
                    }
                    self.external_reload_count = self.external_reload_count.saturating_add(1);
                    self.push_log(pinara_core::tr!(
                        "workbench.interaction.log_watch_external_modified_clean",
                        path = path.display()
                    ));
                    self.open_or_reload_path_inner(
                        path,
                        Some(doc_id),
                        Some(encoding),
                        false,
                        window,
                        cx,
                    );
                } else {
                    // Dirty document: NEVER overwrite unsaved local edits!
                    if let Some(tab) = self.tabs.get_mut(&doc_id) {
                        tab.meta.mark_external_change(ExternalChangeKind::Modified);
                    }
                    let is_active = self.tab_strip.active_id() == Some(doc_id);
                    let already_save_conflict = matches!(
                        &self.document_banner,
                        Some(DocumentBanner::ExternalConflict { doc_id: cur_id, .. })
                            if *cur_id == doc_id
                    );
                    if !already_save_conflict && (is_active || self.document_banner.is_none()) {
                        self.document_banner = Some(DocumentBanner::ExternalModified {
                            doc_id,
                            path: path.clone(),
                            diff_headline: None,
                        });
                        // Compute concise diff headline asynchronously without blocking UI
                        let buffer_text = self.tabs[&doc_id].editor.snapshot_text(cx);
                        let handle = self.runtime.handle();
                        let diff_path = path.clone();
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        handle.spawn(async move {
                            let res =
                                diff_buffer_against_disk(&diff_path, encoding, &buffer_text, 12)
                                    .await;
                            let _ = tx.send(res);
                        });
                        let io_id = self.alloc_io_task_id();
                        let task = cx.spawn_in(window, async move |this, window| {
                            let Ok(res) = rx.await else {
                                return;
                            };
                            let _ = this.update_in(window, |this, _window, cx| {
                                this.io_tasks.remove(&io_id);
                                if let Ok(summary) = res
                                    && let Some(DocumentBanner::ExternalModified {
                                        doc_id: cur_id,
                                        diff_headline,
                                        ..
                                    }) = &mut this.document_banner
                                    && *cur_id == doc_id
                                {
                                    *diff_headline = Some(summary.headline());
                                    cx.notify();
                                }
                            });
                        });
                        self.io_tasks.insert(io_id, task);
                    }
                    self.status_notice = pinara_core::tr!(
                        "workbench.interaction.status_watch_external_modified_dirty",
                        path = path.display()
                    );
                    self.push_log(pinara_core::tr!(
                        "workbench.interaction.log_watch_external_modified_dirty",
                        path = path.display()
                    ));
                    cx.notify();
                }
            }
            WatchEvent::DocumentExternallyRemoved { path, path_key } => {
                let Some(doc_id) = self
                    .tabs
                    .iter()
                    .find(|(_, tab)| tab.meta.path_key == path_key)
                    .map(|(id, _)| *id)
                else {
                    return;
                };

                if let Some(tab) = self.tabs.get_mut(&doc_id) {
                    tab.pending_reload = None;
                    if tab.is_saving {
                        return;
                    }
                    tab.meta
                        .mark_external_change(ExternalChangeKind::DeletedOrRenamed);
                    if !tab.meta.is_dirty() {
                        tab.meta.mark_edited();
                        self.tab_strip.set_dirty(doc_id, true);
                    }
                }
                self.mark_document_changed(&path);

                let is_active = self.tab_strip.active_id() == Some(doc_id);
                if is_active || self.document_banner.is_none() {
                    self.document_banner = Some(DocumentBanner::ExternalDeleted {
                        doc_id,
                        path: path.clone(),
                    });
                }
                self.status_notice = pinara_core::tr!(
                    "workbench.interaction.status_watch_external_removed",
                    path = path.display()
                );
                self.push_log(pinara_core::tr!(
                    "workbench.interaction.log_watch_external_removed",
                    path = path.display()
                ));
                cx.notify();
            }
            WatchEvent::WorkspaceChanged {
                epoch,
                affected_dirs,
                source_changes,
            } => {
                if epoch != self.workspace_epoch {
                    return;
                }
                self.breadcrumb_picker.invalidate_cache();
                for (path, observed_at) in source_changes {
                    self.invalidate_code_graph(&path, cx);
                    if !self.is_path_in_active_build_dir(&path) {
                        // A debounced edit from a previous build can arrive during the next one.
                        if self.build_panel.running && observed_at >= self.build_panel.started_at_ms
                        {
                            self.build_panel.source_modified_during_build = true;
                        }
                        if self.file_watcher.is_none() {
                            self.bump_workspace_input_version();
                        }
                        self.debug_panel.record_source_change(&path, observed_at);
                    }
                }
                cx.notify();
                let dirs_to_refresh: Vec<(PathBuf, FilePathKey)> = {
                    let Some(ws) = self.workspace.as_ref() else {
                        return;
                    };
                    affected_dirs
                        .into_iter()
                        .filter_map(|dir| {
                            let key = FilePathKey::from_path(&dir);
                            let node = ws.find_node(&key)?;
                            let should_reload = node.key == ws.root.key
                                || (node.is_dir()
                                    && node.expanded
                                    && matches!(
                                        node.load_state,
                                        pinara_core::DirectoryLoadState::Loaded { .. }
                                    ));
                            should_reload.then_some((node.path.clone(), key))
                        })
                        .collect()
                };
                for (dir_path, dir_key) in dirs_to_refresh {
                    self.load_directory_children(epoch, dir_path, dir_key, window, cx);
                }
                self.refresh_workspace_ioc_files(cx);
            }
            WatchEvent::CubeMxRegenerated { epoch, batch } => {
                self.handle_cubemx_regenerated(epoch, batch, window, cx);
            }
            WatchEvent::WatcherWarning { message } => {
                self.push_log(pinara_core::tr!(
                    "workbench.interaction.log_watcher_warning",
                    message = &message
                ));
                cx.notify();
            }
        }
    }

    /// Handles platform window close requests (`WM_CLOSE`), intercepting when unsaved tabs exist.
    pub fn handle_window_should_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.exit_drafts.cancel();
        if !self.tab_strip.has_dirty_tabs()
            || (!self.settings_ui.config.confirm_close_dirty
                && !self.settings_ui.config.offer_exit_drafts
                && !self
                    .tabs
                    .values()
                    .any(|tab| tab.meta.is_dirty() && self.needs_close_confirmation(tab)))
        {
            let wait_debug = self.debug_panel.stop_before_close();
            let wait_serial = self.serial_stop_before_close(window, cx);
            if wait_debug || wait_serial || self.finish_editor_session_before_close(window, cx) {
                cx.notify();
                return false;
            }
            self.shutdown_background_services();
            return true;
        }

        let dirty_ids = self.tab_strip.dirty_tab_ids();
        let dirty_names: Vec<String> = dirty_ids
            .iter()
            .filter_map(|id| self.tabs.get(id))
            .map(|tab| {
                tab.meta
                    .path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| tab.meta.path.display().to_string())
            })
            .collect();

        if let Some(&first_dirty) = dirty_ids.first() {
            self.activate_tab(first_dirty, window, cx);
        }

        self.status_notice = pinara_core::tr!(
            "workbench.interaction.status_window_close_intercepted",
            files = dirty_names.join(pinara_core::tr!("workbench.interaction.list_separator"))
        );
        self.pending_close = Some(PendingCloseAction::Close(PendingCloseConfirm {
            tab_ids: dirty_ids,
            dirty_names,
            close_window_after: true,
        }));
        cx.notify();
        false
    }

    fn maybe_finalize_pending_window_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.pending_window_close_after_saves {
            return;
        }
        let any_saving = self.tabs.values().any(|t| t.is_saving);
        if !any_saving
            && !self.save_as_prompt_open
            && self.pending_save_as_queue.is_empty()
            && !self.tab_strip.has_dirty_tabs()
        {
            self.finalize_window_close(window, cx);
        }
    }

    fn finalize_window_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_window_close_after_saves = false;
        // A new edit can arrive while the previous save or session write is finishing.
        if self.handle_window_should_close(window, cx) {
            window.remove_window();
        }
    }

    fn shutdown_background_services(&mut self) {
        self.updates.cancel();
        self.exit_drafts.cancel();
        self.drag_edit.cancel();
        self.preference_transfer.cancel();
        self.debug_panel.stop_default();
        self.flash_panel.cancel();
        self.serial_panel.shutdown();
        self.cancel_workspace_scans();
        self.tools_settings.cancel_all_probes();
        self.quick_install.cancel_all();
        self.cmake_project.cancel_all();
        self.build_panel.cancel_active();
        self.lsp_state.service.shutdown_nowait();
        if let Some(cancel) = &self.active_cancel {
            cancel.cancel();
        }
        if let Some(watcher) = &self.file_watcher {
            watcher.shutdown();
        }
    }

    // -------------------------------------------------------------------------
    // Tool Detection & User Settings (M1 / R-02)
    // -------------------------------------------------------------------------

    fn probe_working_dir(&self) -> PathBuf {
        isolated_tool_probe_working_dir()
    }

    fn untrusted_workspace_root(&self) -> Option<PathBuf> {
        self.workspace
            .as_ref()
            .map(|w| w.root_path.clone())
            .filter(|_| !self.cmake_project.trust_state.is_trusted())
    }

    /// Returns the currently verified executable path for `kind`, ready for M2 `B-01`.
    #[allow(dead_code)]
    pub fn ready_tool_path(&self, kind: ToolKind) -> Option<PathBuf> {
        self.tools_settings
            .report
            .as_ref()
            .and_then(|r| r.ready_tool_path(kind))
            .map(Path::to_path_buf)
    }

    /// Returns the currently verified executable path for any extended `HostToolKind`
    /// (`GnuMake`, `KeilUv4`, `Stm32CubeMx`, `Stm32CubeProgrammerCli`, `PyOcd`, `StLinkGdbServer`, etc.).
    #[allow(dead_code)]
    pub fn ready_host_tool_path(&self, kind: HostToolKind) -> Option<PathBuf> {
        self.tools_settings
            .report
            .as_ref()
            .and_then(|r| r.ready_host_tool_path(kind))
            .map(Path::to_path_buf)
    }

    /// Returns the structured OpenOCD installation (executable + matched `-s <scripts_dir>`) for `F2-02` / `D2-01`.
    #[allow(dead_code)]
    pub fn ready_openocd_installation(&self) -> Option<OpenOcdInstallation> {
        self.tools_settings
            .report
            .as_ref()
            .and_then(ToolchainProbeReport::ready_openocd)
    }

    /// Returns discovered `CompilerProfileSpec` suites, optionally filtered by `CompilerFamily`.
    pub fn discovered_compiler_profiles(
        &self,
        family: Option<CompilerFamily>,
    ) -> Vec<CompilerProfileSpec> {
        let Some(report) = &self.tools_settings.report else {
            return Vec::new();
        };
        report
            .compiler_profiles
            .iter()
            .filter(|p| family.is_none_or(|f| p.family == f))
            .cloned()
            .collect()
    }

    /// Returns the Level-1 local CMSIS-Pack index (`T2-02`) for `F2-01` / `D2-04` / `L2-01`.
    #[allow(dead_code)]
    pub fn cmsis_pack_index(&self) -> Option<&pinara_core::CmsisPackIndex> {
        self.tools_settings.report.as_ref().map(|r| &r.cmsis_packs)
    }

    /// Launches an async Level-2 on-demand `.pdsc` device lookup on the background tokio runtime
    /// (reusing the bounded in-memory `.pdsc` byte cache; zero UI-thread file I/O).
    #[allow(dead_code)]
    pub fn request_pack_device_spec(
        &self,
        chip_query: impl Into<String>,
        preferred_pack_ref: Option<String>,
        preferred_pname: Option<String>,
    ) -> Option<tokio::task::JoinHandle<Result<Option<PackDeviceSpec>, PinaraError>>> {
        let index = self.cmsis_pack_index()?.clone();
        let query = chip_query.into();
        let mem_cache = self.tools_settings.pack_mem_cache.clone();
        Some(self.runtime.handle().spawn(async move {
            resolve_chip_from_pack_index(
                index,
                query,
                preferred_pack_ref,
                preferred_pname,
                Some(mem_cache),
            )
            .await
        }))
    }

    /// Resolves Project Requirement vs Local Profile Selection for any target (`T2-01` / `T2-04`).
    pub fn resolve_toolchain_for_target(
        &self,
        target_name: Option<&str>,
        implicit_family: CompilerFamily,
    ) -> ResolvedToolchainSelection {
        let build_cfg = &self.cmake_project.project_config.build;
        let profiles = self
            .tools_settings
            .report
            .as_ref()
            .map(|r| r.compiler_profiles.as_slice())
            .unwrap_or(&[]);
        let packs = self.cmsis_pack_index();
        resolve_target_toolchain_profile(
            target_name,
            build_cfg.toolchain.as_ref(),
            &build_cfg.target_toolchains,
            build_cfg.toolchain_profile.as_deref(),
            implicit_family,
            Some(&self.cmake_project.local_config),
            &self.tools_settings.draft_config.default_profiles,
            profiles,
            packs,
        )
    }

    /// Authoritative provider-aware target/goal key used for per-target `T2` compiler profile resolution.
    pub fn active_toolchain_target_name(&self) -> Option<String> {
        match self.active_build_provider() {
            Some(BuildProviderKind::KeilUvprojx) => self
                .cmake_project
                .active_keil_target()
                .map(|t| t.target_name.clone()),
            Some(BuildProviderKind::Makefile) => self
                .cmake_project
                .active_makefile_goal()
                .map(str::to_string),
            Some(BuildProviderKind::Cmake | BuildProviderKind::EspIdf) | None => self
                .cmake_project
                .active_target_model()
                .map(|t| t.name.clone())
                .or_else(|| self.cmake_project.selected_target.clone()),
        }
    }

    /// Resolves the active Target's toolchain selection for the currently open workspace across all providers.
    pub fn active_target_toolchain_selection(&self) -> ResolvedToolchainSelection {
        let implicit_family = if self.cmake_project.project_config.build.is_esp_idf() {
            CompilerFamily::EspIdfManaged
        } else {
            match self.active_build_provider() {
                Some(BuildProviderKind::EspIdf) => CompilerFamily::EspIdfManaged,
                Some(BuildProviderKind::KeilUvprojx) => {
                    match self.cmake_project.active_keil_target().map(|t| t.compiler) {
                        Some(KeilCompilerKind::Ac5) => CompilerFamily::KeilAc5,
                        _ => CompilerFamily::KeilAc6,
                    }
                }
                Some(BuildProviderKind::Cmake | BuildProviderKind::Makefile) | None => {
                    CompilerFamily::ArmGnu
                }
            }
        };
        let active_target = self.active_toolchain_target_name();
        self.resolve_toolchain_for_target(active_target.as_deref(), implicit_family)
    }

    /// Builds the deterministic `ResolvedGnuToolchain` injected into CMake presets & child processes (`T2-03`).
    pub fn resolved_gnu_toolchain_for_cmake(&self) -> ResolvedGnuToolchain {
        let target_name = self.active_toolchain_target_name();
        let selection =
            self.resolve_toolchain_for_target(target_name.as_deref(), CompilerFamily::ArmGnu);
        let missing_pin_err = if selection.local_requested_profile_id.is_some()
            && selection.resolved_profile.is_none()
        {
            selection.warning.clone()
        } else {
            None
        };
        let mut gnu_profile = selection
            .resolved_profile
            .filter(|p| p.family == CompilerFamily::ArmGnu);
        let allow_local_path = |p: &Path| -> bool {
            self.cmake_project.trust_state.is_trusted() || !self.is_path_in_workspace(p)
        };
        let local_gcc_override = target_name
            .as_deref()
            .and_then(|t| {
                self.cmake_project
                    .local_config
                    .compiler_path_overrides
                    .get(t)
            })
            .or_else(|| {
                self.cmake_project
                    .local_config
                    .compiler_path_overrides
                    .get("default")
            })
            .or(self
                .cmake_project
                .local_config
                .toolchains
                .arm_gcc_executable
                .as_ref())
            .filter(|p| allow_local_path(p))
            .cloned();
        if let Some(gcc_override) = local_gcc_override
            && let Some(prof) = gnu_profile.as_mut()
            && FilePathKey::from_path(&prof.compiler_c) != FilePathKey::from_path(&gcc_override)
        {
            prof.compiler_cxx = self
                .discovered_compiler_profiles(Some(CompilerFamily::ArmGnu))
                .into_iter()
                .find(|p| {
                    FilePathKey::from_path(&p.compiler_c) == FilePathKey::from_path(&gcc_override)
                })
                .and_then(|p| p.compiler_cxx);
            prof.compiler_c = gcc_override;
        }
        let ninja_exe = self
            .cmake_project
            .local_config
            .toolchains
            .ninja_executable
            .clone()
            .filter(|p| allow_local_path(p))
            .or_else(|| self.ready_tool_path(ToolKind::Ninja));
        let gnu_count = self
            .discovered_compiler_profiles(Some(CompilerFamily::ArmGnu))
            .len();
        let isolation = if selection.selection_source.is_explicit_pin() || gnu_count > 1 {
            BuildDirIsolationPolicy::AlwaysIsolate
        } else {
            BuildDirIsolationPolicy::Auto
        };
        ResolvedGnuToolchain::new(gnu_profile, ninja_exe, isolation)
            .with_missing_pinned_profile_error(missing_pin_err)
    }

    pub(crate) fn build_cmake_toolchain_resolve_context(&self) -> CmakeToolchainResolveContext {
        let allow_local_path = |p: &Path| -> bool {
            self.cmake_project.trust_state.is_trusted() || !self.is_path_in_workspace(p)
        };
        let ninja_executable = self
            .cmake_project
            .local_config
            .toolchains
            .ninja_executable
            .clone()
            .filter(|p| allow_local_path(p))
            .or_else(|| self.ready_tool_path(ToolKind::Ninja));
        CmakeToolchainResolveContext {
            available_profiles: self.discovered_compiler_profiles(None),
            user_family_defaults: self.tools_settings.draft_config.default_profiles.clone(),
            pack_index: self.cmsis_pack_index().cloned(),
            ninja_executable,
            selected_target_hint: self.cmake_project.selected_target.clone(),
        }
    }

    /// Computes live post-configure File API verification against the active GNU toolchain + Ninja (`T2-03` / `T2-04`).
    pub fn active_cmake_toolchain_verification(&self) -> Option<CmakeToolchainVerification> {
        if self.cmake_project.project_config.build.is_esp_idf() {
            return None;
        }
        if let Some(snap) = &self.cmake_project.file_api {
            let gnu_tc = self.resolved_gnu_toolchain_for_cmake();
            return Some(snap.verify_gnu_toolchain_consistency(
                gnu_tc.profile.as_ref(),
                gnu_tc.ninja_executable.as_deref(),
            ));
        }
        self.cmake_project.toolchain_verification.clone()
    }

    pub fn open_settings_modal(
        &mut self,
        page: Option<SettingsPage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_quick_open() {
            self.dismiss_quick_open(window, cx);
        }
        if !self.settings_ui.open {
            self.settings_ui.return_focus = window.focused(cx);
            self.settings_ui.sync_ai(window, cx);
            self.settings_ui.sync_proxy(window, cx);
        }
        self.settings_ui.sync_rulers(window, cx);
        self.settings_ui.sync_exclusions(window, cx);
        if let Some(target) = page {
            self.settings_ui.active_page = target;
            self.settings_ui.clear_search(window, cx);
        }
        self.settings_ui.open = true;
        let input = if self.settings_ui.active_page == SettingsPage::Shortcuts {
            &self.settings_ui.keys_search_input
        } else {
            &self.settings_ui.search_input
        };
        input.update(cx, |state, cx| state.focus(window, cx));
        self.tools_settings.open = self.settings_ui.active_page == SettingsPage::Toolchain;
        match self.settings_ui.active_page {
            SettingsPage::Toolchain => {
                self.ensure_toolchain_loaded_and_probed(window, cx);
                self.ensure_package_managers_detected(window, cx);
            }
            SettingsPage::LanguageServices => {
                self.ensure_toolchain_loaded_and_probed(window, cx);
                self.ensure_package_managers_detected(window, cx);
            }
            SettingsPage::Format => {
                self.ensure_formatters_probed(window, cx);
                self.ensure_package_managers_detected(window, cx);
            }
            SettingsPage::Terminal => {
                self.ensure_terminal_shells_detected(cx);
            }
            _ => {}
        }
        cx.notify();
    }

    pub fn close_settings_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_ui.open || self.tools_settings.open {
            self.settings_ui.open = false;
            self.settings_ui.ai.clear_key_input(window, cx);
            self.custom_theme_ui.cancel();
            self.preference_transfer.cancel();
            self.settings_ui.recording = None;
            self.tools_settings.open = false;
            if let Some(focus) = self.settings_ui.return_focus.take() {
                focus.focus(window, cx);
            }
            cx.notify();
        }
    }

    pub fn toggle_settings_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_ui.open {
            self.close_settings_modal(window, cx);
        } else {
            self.open_settings_modal(None, window, cx);
        }
    }

    pub fn select_settings_page(
        &mut self,
        page: SettingsPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_ui.clear_search(window, cx);
        self.settings_ui.recording = None;
        self.settings_ui.active_page = page;
        self.tools_settings.open = self.settings_ui.open && page == SettingsPage::Toolchain;
        match page {
            SettingsPage::Toolchain => {
                self.ensure_toolchain_loaded_and_probed(window, cx);
                self.ensure_package_managers_detected(window, cx);
            }
            SettingsPage::LanguageServices => {
                self.ensure_toolchain_loaded_and_probed(window, cx);
                self.ensure_package_managers_detected(window, cx);
            }
            SettingsPage::Format => {
                self.ensure_formatters_probed(window, cx);
                self.ensure_package_managers_detected(window, cx);
            }
            SettingsPage::Terminal => {
                self.ensure_terminal_shells_detected(cx);
            }
            _ => {}
        }
        cx.notify();
    }

    fn ensure_toolchain_loaded_and_probed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tools_settings.config_loaded && !self.tools_settings.probing_all {
            self.start_startup_tools_load_and_probe(window, cx);
        } else if self.tools_settings.report.is_none() && !self.tools_settings.probing_all {
            self.start_toolchain_probe(window, cx);
        } else {
            self.tools_settings.sync_inputs_from_draft(window, cx);
        }
    }

    fn start_startup_settings_load(
        &mut self,
        startup_settings: Option<
            Result<pinara_engine::persistence::LoadedAppSettings, pinara_core::PinaraError>,
        >,
        allow_startup_view: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_ui.config_loaded = false;
        let store = self.settings_ui.store.clone();
        let handle = self.runtime.handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.spawn(async move {
            let res = match startup_settings {
                Some(loaded) => loaded,
                None => store.load().await,
            };
            let _ = tx.send((res, pinara_engine::update::installed_by_setup()));
        });

        let io_id = self.alloc_io_task_id();
        let task = cx.spawn_in(window, async move |this, window| {
            let Ok((result, installed_by_setup)) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, window, cx| {
                this.io_tasks.remove(&io_id);
                this.installed_by_setup = installed_by_setup;
                this.settings_ui.config_loaded = true;
                match result {
                    Ok(mut loaded) => {
                        let pre_load_decisions =
                            std::mem::take(&mut this.settings_ui.config.workspace_trust_decisions);
                        let merged_pre_load = !pre_load_decisions.is_empty();
                        for (key, state) in pre_load_decisions {
                            loaded.settings.workspace_trust_decisions.insert(key, state);
                        }
                        this.settings_ui.config_load_error = None;
                        this.settings_ui.last_save_error = None;
                        this.settings_ui.config = loaded.settings;
                        this.settings_ui.sync_ai(window, cx);
                        this.settings_ui.sync_proxy(window, cx);
                        if let Some(err) = this.settings_ui.exclusion_error() {
                            this.notices.error(pinara_core::tr!(
                                "workbench.file_preferences.exclusion_error",
                                reason = err
                            ));
                        }
                        if loaded.existed_on_disk {
                            this.sidebar_visible = this.settings_ui.config.show_sidebar_on_startup;
                            this.terminal_panel_visible =
                                this.settings_ui.config.show_bottom_panel_on_startup;
                        }
                        this.apply_app_settings_live(window, cx);
                        if this.auto_update_enabled() {
                            this.start_update(true, window, cx);
                        }
                        if allow_startup_view && this.tabs.is_empty() {
                            use pinara_core::settings::StartupView;
                            match this.settings_ui.config.startup_view {
                                StartupView::Welcome => {}
                                StartupView::NewFile => {
                                    this.new_untitled_tab(window, cx);
                                }
                                StartupView::Terminal => {
                                    this.open_or_focus_terminal_tab(window, cx)
                                }
                            }
                        }
                        if this.is_terminal_panel_visible() && this.terminal_panel.tabs.is_empty() {
                            this.start_default_terminal(false, window, cx);
                        }
                        if merged_pre_load {
                            this.persist_app_settings(window, cx);
                        }
                    }
                    Err(err) => {
                        ui::apply_window_typography(&this.settings_ui.config, window, cx);
                        this.settings_ui.config_load_error = Some(err.to_string());
                        this.notices.error(pinara_core::tr!(
                            "settings.general.config_io_error",
                            err = err
                        ));
                        this.push_log(pinara_core::tr!(
                            "workbench.interaction.log_settings_load_failed",
                            err = &err
                        ));
                    }
                }
                this.evaluate_workspace_trust_if_ready(window, cx);
                if this.workspace.is_none() && !this.tabs.is_empty() {
                    this.reconcile_lsp_session(false, cx);
                }
                cx.notify();
            });
        });
        self.io_tasks.insert(io_id, task);
    }

    pub(crate) fn ensure_app_settings_writable(&mut self, cx: &mut Context<Self>) -> bool {
        let message = if self.settings_ui.config_load_error.is_some() {
            pinara_core::tr!("settings.general.write_blocked_load_failed")
        } else if !self.settings_ui.config_loaded {
            pinara_core::tr!("settings.general.write_blocked_loading")
        } else {
            return true;
        };
        self.settings_ui.last_save_error = Some(message.to_owned());
        self.report_error(message.to_owned());
        cx.notify();
        false
    }

    pub fn update_app_settings(
        &mut self,
        mutate: impl FnOnce(&mut AppSettings),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ensure_app_settings_writable(cx) {
            return;
        }
        let mut next = self.settings_ui.config.clone();
        mutate(&mut next);
        if let Err(error) = next.validate() {
            self.settings_ui.last_save_error = Some(error.to_string());
            self.notices.error(pinara_core::tr!(
                "settings.general.config_io_error",
                err = error
            ));
            cx.notify();
            return;
        }
        let previous = std::mem::replace(&mut self.settings_ui.config, next);
        if self.settings_ui.config.network_proxy != previous.network_proxy {
            self.settings_ui.sync_proxy(window, cx);
        }
        if self.settings_ui.config.editor_rulers != previous.editor_rulers {
            self.settings_ui.sync_rulers(window, cx);
        }
        if self.settings_ui.config.tree_exclude_patterns != previous.tree_exclude_patterns {
            self.settings_ui.sync_exclusions(window, cx);
        }
        self.apply_app_settings_live(window, cx);
        self.persist_editor_session(cx);
        if self.settings_ui.config.show_hidden_and_ignored != previous.show_hidden_and_ignored
            && self.workspace.is_some()
        {
            self.refresh_workspace(window, cx);
        }
        if previous.git_enabled != self.settings_ui.config.git_enabled {
            if self.settings_ui.config.git_enabled {
                self.refresh_git_status(window, cx);
            } else {
                self.reset_workspace_git(window, cx);
            }
        }
        if (self.settings_ui.config.lsp_auto_start && !previous.lsp_auto_start)
            || self.settings_ui.config.lsp_module_enabled != previous.lsp_module_enabled
        {
            self.reconcile_lsp_session(false, cx);
        }
        if self.settings_ui.config.format_commands != previous.format_commands {
            self.start_formatter_probe(window, cx);
        }
        self.persist_app_settings(window, cx);
        cx.notify();
    }

    pub fn reset_all_app_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.update_app_settings(
            |s| {
                let themes = std::mem::take(&mut s.custom_themes.themes);
                *s = AppSettings::default();
                s.custom_themes.themes = themes;
            },
            window,
            cx,
        );
        if self.settings_ui.last_save_error.is_some() {
            return;
        }
        self.report_success(
            pinara_core::tr!("workbench.interaction.status_settings_reset_all").to_string(),
        );
        cx.notify();
    }

    /// Evaluates trust for the currently opened workspace once both `settings.toml`
    /// and normalized workspace root scanning have completed.
    fn evaluate_workspace_trust_if_ready(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.settings_ui.config_loaded {
            return;
        }
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
        let epoch = ws.epoch;
        if self.workspace_root_ready_epoch != Some(epoch) {
            return;
        }
        if self.workspace_trust_evaluated_epoch == Some(epoch) {
            return;
        }
        self.workspace_trust_evaluated_epoch = Some(epoch);

        if self.cmake_project.trust_state.is_trusted() {
            return;
        }

        let root = ws.root_path.clone();
        match self.settings_ui.config.resolve_workspace_trust(&root) {
            WorkspaceTrustResolution::Remembered(WorkspaceTrustState::Trusted) => {
                self.cmake_project.trust_state = WorkspaceTrustState::Trusted;
                self.workspace_trust_modal = None;
                self.build_panel.trust_gate_pending_action = None;
                self.push_log(pinara_core::tr!(
                    "workbench.interaction.log_trust_remembered_trusted",
                    path = root.display()
                ));
                self.refresh_derived_clangd_database_if_trusted(window, cx);
            }
            WorkspaceTrustResolution::Remembered(WorkspaceTrustState::Untrusted) => {
                self.cmake_project.trust_state = WorkspaceTrustState::Untrusted;
                self.workspace_trust_modal = None;
                self.push_log(pinara_core::tr!(
                    "workbench.interaction.log_trust_remembered_restricted",
                    path = root.display()
                ));
            }
            WorkspaceTrustResolution::AutoTrusted => {
                self.cmake_project.trust_state = WorkspaceTrustState::Trusted;
                self.workspace_trust_modal = None;
                self.build_panel.trust_gate_pending_action = None;
                self.push_log(pinara_core::tr!(
                    "workbench.interaction.log_trust_auto_trusted",
                    path = root.display()
                ));
                self.refresh_derived_clangd_database_if_trusted(window, cx);
            }
            WorkspaceTrustResolution::NeedsPrompt => {
                self.cmake_project.trust_state = WorkspaceTrustState::Untrusted;
                self.workspace_trust_modal = Some(WorkspaceTrustModalState {
                    workspace_epoch: epoch,
                    workspace_root: root,
                    auto_trust_checked: false,
                    first_open_prompt: true,
                });
            }
        }
        if self.cmake_project.trust_state.is_trusted() {
            self.auto_detect_board(cx);
            self.refresh_git_status(window, cx);
        }
    }

    /// Manually opens the workspace trust dialog from the status bar for the active folder.
    pub fn open_workspace_trust_modal(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
        self.workspace_trust_modal = Some(WorkspaceTrustModalState {
            workspace_epoch: ws.epoch,
            workspace_root: ws.root_path.clone(),
            auto_trust_checked: self.settings_ui.config.auto_trust_new_workspaces,
            first_open_prompt: false,
        });
        cx.notify();
    }

    /// Dismisses the workspace trust modal without changing the current trust state.
    pub fn dismiss_workspace_trust_modal(&mut self, cx: &mut Context<Self>) {
        if self.workspace_trust_modal.take().is_some() {
            cx.notify();
        }
    }

    pub fn toggle_workspace_trust_modal_auto_trust(&mut self, cx: &mut Context<Self>) {
        if let Some(modal) = self.workspace_trust_modal.as_mut() {
            modal.auto_trust_checked = !modal.auto_trust_checked;
            cx.notify();
        }
    }

    /// Applies and persists the user's explicit Trusted / Restricted choice for the active workspace.
    pub fn apply_workspace_trust_choice(
        &mut self,
        state: WorkspaceTrustState,
        enable_auto_trust_new: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ensure_app_settings_writable(cx) {
            return;
        }
        let root = self
            .workspace
            .as_ref()
            .map(|w| w.root_path.clone())
            .or_else(|| {
                self.workspace_trust_modal
                    .as_ref()
                    .filter(|m| m.workspace_epoch == self.workspace_epoch)
                    .map(|m| m.workspace_root.clone())
            });
        self.workspace_trust_modal = None;
        self.workspace_trust_evaluated_epoch = Some(self.workspace_epoch);
        self.cmake_project.trust_state = state;

        let Some(root) = root else {
            cx.notify();
            return;
        };

        self.update_app_settings(
            |s| {
                s.record_workspace_trust_decision(&root, state);
                if state.is_trusted() && enable_auto_trust_new {
                    s.auto_trust_new_workspaces = true;
                }
            },
            window,
            cx,
        );

        if state.is_trusted() {
            self.auto_detect_board(cx);
            self.refresh_git_status(window, cx);
            self.build_panel.trust_gate_pending_action = None;
            self.refresh_derived_clangd_database_if_trusted(window, cx);
            self.report_success(if enable_auto_trust_new {
                pinara_core::tr!("workbench.interaction.status_trust_enabled_with_auto").to_string()
            } else {
                pinara_core::tr!("workbench.interaction.status_trust_enabled").to_string()
            });
            self.push_log(pinara_core::tr!(
                "workbench.interaction.log_trust_user_trusted",
                path = root.display()
            ));
            let _ = self.maybe_resume_pending_trust_workflow(window, cx);
        } else {
            self.invalidate_pending_trust_requests();
            self.reset_workspace_git(window, cx);
            self.reconcile_lsp_session(false, cx);
            self.report_success(
                pinara_core::tr!("workbench.interaction.status_trust_restricted").to_string(),
            );
            self.push_log(pinara_core::tr!(
                "workbench.interaction.log_trust_user_restricted",
                path = root.display()
            ));
        }
        cx.notify();
    }

    pub fn clear_workspace_trust_decisions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.update_app_settings(|s| s.clear_workspace_trust_decisions(), window, cx);
        if self.settings_ui.last_save_error.is_some() {
            return;
        }
        self.report_success(
            pinara_core::tr!("workbench.interaction.status_trust_decisions_cleared").to_string(),
        );
        cx.notify();
    }

    fn record_active_workspace_trusted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.cmake_project.trust_state.is_trusted() {
            self.cmake_project.trust_state = WorkspaceTrustState::Trusted;
            self.refresh_git_status(window, cx);
            self.refresh_derived_clangd_database_if_trusted(window, cx);
        }
        self.workspace_trust_modal = None;
        self.workspace_trust_evaluated_epoch = Some(self.workspace_epoch);
        let Some(root) = self.workspace.as_ref().map(|w| w.root_path.clone()) else {
            return;
        };
        if self.settings_ui.config.workspace_trust_decision(&root)
            == Some(WorkspaceTrustState::Trusted)
        {
            return;
        }
        if self.settings_ui.config_loaded {
            self.update_app_settings(
                |s| s.record_workspace_trust_decision(&root, WorkspaceTrustState::Trusted),
                window,
                cx,
            );
        } else {
            self.settings_ui
                .config
                .record_workspace_trust_decision(&root, WorkspaceTrustState::Trusted);
        }
    }

    pub fn set_language_preference(
        &mut self,
        preference: pinara_core::LanguagePreference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_app_settings(|cfg| cfg.language = preference, window, cx);
        if self.settings_ui.last_save_error.is_some() {
            return;
        }
        self.report_success(pinara_core::tr!("workbench.language.changed").to_owned());
    }

    fn apply_app_settings_live(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        pinara_engine::network::set_proxy(self.settings_ui.config.network_proxy.clone());
        self.refresh_display_language(window, cx);
        self.sync_vim_mode(window, cx);
        self.refresh_background(window, cx);
        let cfg = &self.settings_ui.config;
        ui::apply_window_typography(cfg, window, cx);
        if !cfg.git_enabled {
            if self.results_tab == Some(ResultsTab::GitHistory) {
                self.results_tab = Some(ResultsTab::Output);
            }
            self.git_panel.log.open_in_editor = false;
        }
        if !cfg.lsp_module_enabled || !cfg.show_status_bar {
            self.lsp_state.status_open = false;
        }

        commands::install(&cfg.keybindings, cx);
        crate::editor::apply_pair_preferences(cfg, cx);
        for tab in self.tabs.values_mut() {
            if !cfg.align_delimited {
                tab.table = Default::default();
            }
            if cfg.auto_save != AutoSaveMode::AfterDelay {
                tab.delayed_save = None;
            }
            tab.editor.apply_settings(cfg, window, cx);
            if let Some(snapshot) = &mut tab.disk_snapshot {
                snapshot.apply_settings(cfg, window, cx);
            }
        }

        self.directory_filter.show_hidden = cfg.show_hidden_and_ignored;
        self.directory_filter.show_ignored = cfg.show_hidden_and_ignored;

        self.build_panel.unsaved_policy = cfg.unsaved_files_policy;
        let logical_cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        self.build_panel.parallel_jobs = cfg.effective_build_parallel_jobs(logical_cpus);
        self.build_panel.auto_scroll = cfg.build_auto_scroll;
        self.build_panel.errors_only_filter = cfg.build_errors_only;
        if !cfg.show_build_flash_success {
            self.success_notice = None;
        }
        self.sync_tree_state(cx);
    }

    fn refresh_display_language(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if crate::language::apply(self.settings_ui.config.language, cx) {
            self.settings_ui.refresh_placeholders(window, cx);
            self.tools_settings.refresh_placeholders(window, cx);
            self.cubemx_state.refresh_placeholder(window, cx);
            self.refresh_git_placeholders(window, cx);
            self.refresh_serial_send_placeholder(window, cx);
            if let Some(draft) = &self.new_entry {
                let placeholder = if draft.rename_from.is_some() {
                    pinara_core::tr!("workbench.interaction.placeholder_rename_entry")
                } else if draft.is_dir {
                    pinara_core::tr!("workbench.interaction.placeholder_new_folder_name")
                } else {
                    pinara_core::tr!("workbench.interaction.placeholder_new_file_name")
                };
                self.new_entry_input.update(cx, |input, cx| {
                    input.set_placeholder(placeholder, window, cx)
                });
            }
            self.sync_tree_state(cx);
            cx.refresh_windows();
        }
    }

    fn persist_app_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ensure_app_settings_writable(cx) {
            return;
        }
        self.settings_save_request += 1;
        let request = self.settings_save_request;
        self.settings_ui.saving = true;
        self.settings_ui.last_save_error = None;

        let handle = self.runtime.handle();
        let save = self
            .settings_ui
            .store
            .save(&handle, &self.settings_ui.config);
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.spawn(async move {
            let res = save.await;
            let _ = tx.send(res);
        });

        let io_id = self.alloc_io_task_id();
        let task = cx.spawn_in(window, async move |this, window| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, _window, cx| {
                this.io_tasks.remove(&io_id);
                if this.settings_save_request != request {
                    return;
                }
                this.settings_ui.saving = false;
                if let Err(err) = result {
                    this.settings_ui.last_save_error = Some(err.to_string());
                    this.notices.error(pinara_core::tr!(
                        "settings.general.config_io_error",
                        err = err
                    ));
                    this.push_log(pinara_core::tr!(
                        "workbench.interaction.log_settings_save_failed",
                        err = &err
                    ));
                }
                cx.notify();
            });
        });
        self.io_tasks.insert(io_id, task);
    }

    pub fn copy_text_to_clipboard(&mut self, text: String, notice: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.report_success(notice.to_string());
        cx.notify();
    }

    pub fn open_external_url(&mut self, url: &str, cx: &mut Context<Self>) {
        cx.open_url(url);
        self.report_success(pinara_core::tr!(
            "workbench.interaction.status_opened_in_browser",
            url = url
        ));
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Quick Install for Missing Toolchains, Language Server & Formatters
    // -------------------------------------------------------------------------

    pub fn ensure_package_managers_detected(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.quick_install.inventory_loaded || self.quick_install.inventory_probing {
            return;
        }
        self.refresh_package_managers(window, cx);
    }

    pub fn refresh_package_managers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(test)]
        if let Some(override_inv) = self.quick_install.test_inventory_override.clone() {
            self.quick_install.inventory = override_inv;
            self.quick_install.inventory_loaded = true;
            self.quick_install.inventory_probing = false;
            cx.notify();
            return;
        }

        self.quick_install.inventory_probing = true;
        let handle = self.runtime.handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.spawn(async move {
            let inv = detect_package_managers().await;
            let _ = tx.send(inv);
        });

        let task = cx.spawn_in(window, async move |this, window| {
            let Ok(inventory) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, _window, cx| {
                let detected_list: Vec<&'static str> = inventory
                    .managers
                    .keys()
                    .map(|k| k.display_name())
                    .collect();
                this.quick_install.inventory = inventory;
                this.quick_install.inventory_loaded = true;
                this.quick_install.inventory_probing = false;
                let summary = if detected_list.is_empty() {
                    pinara_core::tr!("workbench.interaction.install_no_package_manager").to_string()
                } else {
                    detected_list.join(", ")
                };
                this.push_log(pinara_core::tr!(
                    "workbench.interaction.log_install_managers_detected",
                    summary = &summary
                ));
                cx.notify();
            });
        });
        self.quick_install.inventory_task = task;
        cx.notify();
    }

    pub fn ensure_formatters_probed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quick_install.formatter_probes_loaded || self.quick_install.formatter_probing {
            return;
        }
        self.start_formatter_probe(window, cx);
    }

    pub fn start_formatter_probe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.quick_install.formatter_probe_epoch =
            self.quick_install.formatter_probe_epoch.saturating_add(1);
        let epoch = self.quick_install.formatter_probe_epoch;
        self.quick_install.formatter_probing = true;

        let custom_commands = self.settings_ui.config.format_commands.clone();
        let handle = self.runtime.handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.spawn(async move {
            let results = probe_all_formatters_async(custom_commands).await;
            let _ = tx.send(results);
        });

        let task = cx.spawn_in(window, async move |this, window| {
            let Ok(results) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, _window, cx| {
                if this.quick_install.formatter_probe_epoch != epoch {
                    return;
                }
                this.quick_install.formatter_probes = results;
                this.quick_install.formatter_probes_loaded = true;
                this.quick_install.formatter_probing = false;
                cx.notify();
            });
        });
        self.quick_install.formatter_probe_task = task;
        cx.notify();
    }

    pub fn start_quick_install(
        &mut self,
        target: InstallTarget,
        recipe_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.quick_install.is_installing(target) {
            self.report_warning(pinara_core::tr!(
                "workbench.interaction.status_install_already_running",
                target = target.display_name()
            ));
            cx.notify();
            return;
        }

        let available_mgrs = self.quick_install.available_managers();
        let recipe = match recipe_id {
            Some(id) => find_recipe_by_id(target, id).copied(),
            None => recommended_recipe_for_target(target, &available_mgrs).copied(),
        };
        let Some(recipe) = recipe else {
            self.report_warning(pinara_core::tr!(
                "workbench.interaction.status_install_no_recipe",
                target = target.display_name()
            ));
            cx.notify();
            return;
        };

        let Some(resolved_manager) = self.quick_install.inventory.get(recipe.manager).cloned()
        else {
            self.report_warning(pinara_core::tr!(
                "workbench.interaction.status_install_manager_missing",
                manager = recipe.manager.display_name(),
                target = target.display_name()
            ));
            cx.notify();
            return;
        };

        // Also avoid launching a duplicate install if another target sharing the same bundle is running.
        for &provided in recipe.provides {
            if self.quick_install.is_installing(provided) {
                self.status_notice = pinara_core::tr!(
                    "workbench.interaction.status_install_bundle_running",
                    target = target.display_name()
                );
                cx.notify();
                return;
            }
        }

        let job_id = self.quick_install.alloc_job_id();
        let cancel = CancelToken::new();
        let options = QuickInstallOptions::for_working_dir(self.probe_working_dir());
        let cmd_preview = recipe.command_preview();

        self.push_log(pinara_core::tr!(
            "workbench.interaction.log_install_started",
            target = target.display_name(),
            manager = recipe.manager.display_name(),
            command = &cmd_preview
        ));
        self.status_notice = pinara_core::tr!(
            "workbench.interaction.status_install_starting",
            manager = recipe.manager.display_name(),
            target = target.display_name()
        );

        enum InstallStreamMsg {
            Progress(String),
            Finished(InstallOutcome),
        }

        let (ui_tx, mut ui_rx) = tokio::sync::mpsc::channel::<InstallStreamMsg>(32);
        let (prog_tx, mut prog_rx) = tokio::sync::mpsc::channel::<InstallProgressUpdate>(32);

        let handle = self.runtime.handle();
        let cancel_bg = cancel.clone();
        let ui_tx_prog = ui_tx.clone();
        handle.spawn(async move {
            while let Some(upd) = prog_rx.recv().await {
                if ui_tx_prog
                    .try_send(InstallStreamMsg::Progress(upd.line))
                    .is_err()
                {
                    // Drop noisy intermediate lines if UI lags; final Finished is always awaited.
                }
            }
        });
        handle.spawn(async move {
            let outcome = run_quick_install(
                job_id,
                target,
                recipe,
                resolved_manager,
                options,
                cancel_bg,
                Some(prog_tx),
            )
            .await;
            let _ = ui_tx.send(InstallStreamMsg::Finished(outcome)).await;
        });

        let task = cx.spawn_in(window, async move |this, window| {
            while let Some(msg) = ui_rx.recv().await {
                match msg {
                    InstallStreamMsg::Progress(line) => {
                        let keep_going = this
                            .update_in(window, |this, _window, cx| {
                                let Some(job) = this.quick_install.jobs.get_mut(&target) else {
                                    return false;
                                };
                                if job.job_id != job_id {
                                    return false;
                                }
                                job.push_progress_line(line);
                                cx.notify();
                                true
                            })
                            .unwrap_or(false);
                        if !keep_going {
                            break;
                        }
                    }
                    InstallStreamMsg::Finished(outcome) => {
                        let _ = this.update_in(window, |this, window, cx| {
                            let Some(job) = this.quick_install.jobs.get_mut(&target) else {
                                return;
                            };
                            if job.job_id != job_id {
                                return;
                            }
                            job.cancel = None;
                            let recipe_done = job.recipe;

                            match outcome {
                                InstallOutcome::Succeeded { summary, .. } => {
                                    job.status = InstallJobUiStatus::Succeeded {
                                        summary: summary.clone(),
                                    };
                                    this.report_success(summary.clone());
                                    this.push_log(pinara_core::tr!(
                                        "workbench.interaction.log_install_succeeded",
                                        summary = &summary
                                    ));
                                    if recipe_done.provides_toolchain() {
                                        this.start_toolchain_probe(window, cx);
                                    }
                                    if recipe_done.provides_formatter() {
                                        this.start_formatter_probe(window, cx);
                                    }
                                }
                                InstallOutcome::Failed {
                                    summary, detail, ..
                                } => {
                                    job.status = InstallJobUiStatus::Failed {
                                        summary: summary.clone(),
                                        detail: detail.clone(),
                                    };
                                    this.report_error(pinara_core::tr!(
                                        "workbench.interaction.status_install_failed",
                                        target = target.display_name(),
                                        summary = &summary
                                    ));
                                    this.push_log(pinara_core::tr!(
                                        "workbench.interaction.log_install_failed",
                                        target = target.display_name(),
                                        summary = &summary,
                                        detail = &detail
                                    ));
                                }
                                InstallOutcome::TimedOut { timeout_secs } => {
                                    let summary = pinara_core::tr!(
                                        "workbench.interaction.install_timed_out_summary",
                                        timeout_secs = timeout_secs
                                    );
                                    let detail = pinara_core::tr!(
                                        "workbench.interaction.install_timed_out_detail"
                                    )
                                    .to_string();
                                    job.status = InstallJobUiStatus::Failed {
                                        summary: summary.clone(),
                                        detail,
                                    };
                                    this.report_error(pinara_core::tr!(
                                        "workbench.interaction.status_install_timed_out",
                                        target = target.display_name(),
                                        summary = &summary
                                    ));
                                    this.push_log(pinara_core::tr!(
                                        "workbench.interaction.log_install_timed_out",
                                        target = target.display_name(),
                                        summary = &summary
                                    ));
                                }
                                InstallOutcome::Cancelled => {
                                    job.status = InstallJobUiStatus::Cancelled;
                                    this.report_info(pinara_core::tr!(
                                        "workbench.interaction.status_install_cancelled",
                                        target = target.display_name()
                                    ));
                                    this.push_log(pinara_core::tr!(
                                        "workbench.interaction.log_install_cancelled",
                                        target = target.display_name()
                                    ));
                                }
                                InstallOutcome::ManagerUnavailable { manager, hint } => {
                                    let summary = pinara_core::tr!(
                                        "workbench.interaction.install_manager_unavailable",
                                        manager = manager.display_name()
                                    );
                                    job.status = InstallJobUiStatus::Failed {
                                        summary: summary.clone(),
                                        detail: hint,
                                    };
                                    this.report_error(summary);
                                }
                            }
                            cx.notify();
                        });
                        break;
                    }
                }
            }
        });

        self.quick_install.jobs.insert(
            target,
            InstallJobEntry {
                job_id,
                primary_target: target,
                recipe,
                status: InstallJobUiStatus::Installing {
                    latest_line: None,
                    recent_lines: Vec::new(),
                },
                cancel: Some(cancel),
                _task: task,
            },
        );
        cx.notify();
    }

    pub fn cancel_quick_install(&mut self, target: InstallTarget, cx: &mut Context<Self>) {
        if let Some(job) = self.quick_install.jobs.get_mut(&target)
            && let Some(token) = job.cancel.take()
        {
            token.cancel();
            self.status_notice = pinara_core::tr!(
                "workbench.interaction.status_install_cancelling",
                target = target.display_name()
            );
            cx.notify();
        }
    }

    pub fn dismiss_quick_install_status(&mut self, target: InstallTarget, cx: &mut Context<Self>) {
        let can_remove = self
            .quick_install
            .jobs
            .get(&target)
            .is_some_and(|j| !j.status.is_installing());
        if can_remove {
            self.quick_install.jobs.remove(&target);
            cx.notify();
        }
    }

    pub fn open_tool_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_modal(Some(SettingsPage::Toolchain), window, cx);
    }

    pub fn close_tool_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_settings_modal(window, cx);
    }

    pub fn toggle_tool_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_settings_modal(window, cx);
    }

    pub fn start_startup_tools_load_and_probe(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let store = self.tools_settings.store.clone();
        let handle = self.runtime.handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.spawn(async move {
            let res = store.load().await;
            let _ = tx.send(res);
        });

        let io_id = self.alloc_io_task_id();
        let task = cx.spawn_in(window, async move |this, window| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, window, cx| {
                this.io_tasks.remove(&io_id);
                this.tools_settings.config_loaded = true;
                match result {
                    Ok(loaded) => {
                        if this.tools_settings.saved_config.esp_idf_installation
                            != loaded.config.esp_idf_installation
                        {
                            this.tools_settings.esp_idf.sdk = None;
                        }
                        this.tools_settings.saved_config = loaded.config.clone();
                        this.tools_settings.draft_config = loaded.config;
                        this.tools_settings.config_existed_on_disk = loaded.existed_on_disk;
                        this.tools_settings.migrated_from_schema = loaded.migrated_from_schema;
                        this.tools_settings.config_load_error = None;
                        this.notices
                            .clear_action(notices::NoticeAction::ReloadTools);
                        if let Some(from) = loaded.migrated_from_schema {
                            this.notices.warning(pinara_core::tr!(
                                "settings.tools.alert_migrated_v1",
                                from = from,
                                to = pinara_core::USER_TOOLS_SCHEMA_VERSION
                            ));
                        }
                        this.tools_settings.dirty = false;
                        this.tools_settings.sync_inputs_from_draft(window, cx);
                        let mx_val = this
                            .tools_settings
                            .draft_config
                            .cubemx_path
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default();
                        this.cubemx_state.sync_input_value(mx_val, window, cx);
                        if loaded.existed_on_disk {
                            this.push_log(pinara_core::tr!(
                                "workbench.interaction.log_tools_config_loaded",
                                path = loaded.path.display()
                            ));
                        }
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        this.tools_settings.config_load_error = Some(msg.clone());
                        this.notices.push(
                            BannerTone::Danger,
                            pinara_core::tr!("settings.tools.alert_load_failed", error = &msg),
                            Some(notices::NoticeAction::ReloadTools),
                        );
                        this.tools_settings.config_existed_on_disk = true;
                        this.push_log(pinara_core::tr!(
                            "workbench.interaction.log_tools_config_load_failed",
                            msg = &msg
                        ));
                    }
                }
                this.start_toolchain_probe(window, cx);
            });
        });
        self.io_tasks.insert(io_id, task);
    }

    pub fn reload_tools_config_from_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.status_notice =
            pinara_core::tr!("workbench.interaction.status_reloading_tools_config").to_string();
        cx.notify();
        self.start_startup_tools_load_and_probe(window, cx);
    }

    pub fn start_toolchain_probe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.probe_cubemx_installation(window, cx);
        if let Some(prev) = self.tools_settings.active_probe_cancel.take() {
            prev.cancel();
        }
        self.tools_settings.probe_epoch = self.tools_settings.probe_epoch.saturating_add(1);
        let epoch = self.tools_settings.probe_epoch;
        let cancel = CancelToken::new();
        self.tools_settings.active_probe_cancel = Some(cancel.clone());
        self.tools_settings.probing_all = true;

        let config = self.tools_settings.draft_config.clone();
        let esp_selection = self
            .tools_settings
            .saved_config
            .esp_idf_installation
            .clone();
        let options = self
            .tools_settings
            .build_discovery_options(self.probe_working_dir(), epoch);
        let untrusted_ws = self.untrusted_workspace_root();
        let handle = self.runtime.handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.spawn(async move {
            let reports = tokio::join!(
                probe_toolchains_isolated(
                    &config,
                    options,
                    untrusted_ws.as_deref(),
                    cancel.clone()
                ),
                EspIdfProbe::run(esp_selection.as_deref(), cancel)
            );
            let _ = tx.send(reports);
        });

        let task = cx.spawn_in(window, async move |this, window| {
            let Ok((report, esp)) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, window, cx| {
                // Stale-result protection across rapid re-probes
                if report.probe_epoch != this.tools_settings.probe_epoch {
                    return;
                }
                this.tools_settings.probing_all = false;
                this.tools_settings.active_probe_cancel = None;
                this.tools_settings.esp_idf = esp;
                if let Some(err) = &this.tools_settings.esp_idf.error {
                    this.notices.error(err.clone());
                }
                this.sync_esp_build_dir(window, cx);
                let counts = report.summary_counts();
                let mut detail_parts = Vec::new();
                for &kind in ToolKind::ALL {
                    if let Some(entry) = report.entry(kind) {
                        if let Some(active) = &entry.active
                            && active.status.is_available()
                        {
                            let ver = active.version.as_deref().unwrap_or("?");
                            detail_parts.push(format!("{}=v{ver}", kind.id()));
                        } else {
                            detail_parts.push(format!(
                                "{}={}",
                                kind.id(),
                                entry.effective_status().short_badge()
                            ));
                        }
                    }
                }
                let summary_line = pinara_core::tr!(
                    "workbench.interaction.log_toolchain_probe_done",
                    ready = counts.ready,
                    total = counts.total,
                    missing = counts.missing,
                    invalid = counts.invalid,
                    details = detail_parts.join(", ")
                );
                let has_drift = report.has_version_drift();
                if this.cubemx_state.probe.resolved_path.is_none()
                    && this.cubemx_state.probe.error.is_none()
                    && let Some(det) = report
                        .host_tools
                        .get(&HostToolKind::Stm32CubeMx)
                        .filter(|d| d.available)
                    && let Some(cubemx_path) = det.path.clone()
                {
                    let display = cubemx_path.display().to_string();
                    this.cubemx_state.probe.resolved_path = Some(cubemx_path.clone());
                    this.cubemx_state.probe.source = det.source;
                    if !this
                        .cubemx_state
                        .probe
                        .candidate_paths
                        .contains(&cubemx_path)
                    {
                        this.cubemx_state.probe.candidate_paths.push(cubemx_path);
                    }
                    if this
                        .tools_settings
                        .draft_config
                        .configured_host_tool_path(HostToolKind::Stm32CubeMx)
                        .is_none()
                    {
                        this.cubemx_state.sync_input_value(display, window, cx);
                    }
                }
                this.tools_settings.report = Some(report);
                this.auto_detect_board(cx);
                this.tools_settings.sync_inputs_from_draft(window, cx);
                this.sync_cmake_presets_for_active_toolchain(window, cx);
                crate::panels::cmake_project::notify_compiler_issues(this);
                this.refresh_derived_clangd_database_if_trusted(window, cx);
                this.push_log(summary_line);
                if has_drift {
                    this.notices
                        .warning(pinara_core::tr!("settings.tools.alert_version_drift").into());
                    this.push_log(pinara_core::tr!(
                        "workbench.interaction.log_toolchain_version_drift"
                    ));
                }
                if this.tools_settings.open {
                    this.status_notice = pinara_core::tr!(
                        "workbench.interaction.status_toolchain_probe_done",
                        ready = counts.ready,
                        total = counts.total,
                        missing = counts.missing,
                        invalid = counts.invalid
                    );
                    if counts.invalid > 0 {
                        this.notices.warning(this.status_notice.clone());
                    } else {
                        this.notices.success(this.status_notice.clone());
                    }
                }
                cx.notify();
            });
        });
        self.tools_settings.probe_task = task;
        cx.notify();
    }

    pub fn cancel_toolchain_probe(&mut self, cx: &mut Context<Self>) {
        if !self.tools_settings.is_any_probing() {
            return;
        }
        self.tools_settings.probe_epoch = self.tools_settings.probe_epoch.saturating_add(1);
        for epoch in self.tools_settings.single_probe_epochs.values_mut() {
            *epoch = epoch.saturating_add(1);
        }
        self.tools_settings.cancel_all_probes();
        self.report_info(
            pinara_core::tr!("workbench.interaction.status_toolchain_probe_cancelled").to_string(),
        );
        self.push_log(pinara_core::tr!(
            "workbench.interaction.log_toolchain_probe_cancelled"
        ));
        cx.notify();
    }

    pub(crate) fn on_tool_path_input_changed(
        &mut self,
        kind: ToolKind,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let trimmed = text.trim();
        let matches_auto = self
            .tools_settings
            .auto_detected_display_path(kind)
            .as_deref()
            .is_some_and(|auto_path| auto_path == trimmed);

        let next_path = if trimmed.is_empty() {
            None
        } else if matches_auto
            && self
                .tools_settings
                .draft_config
                .configured_path(kind)
                .is_none()
        {
            return;
        } else if matches_auto
            && self
                .tools_settings
                .saved_config
                .configured_path(kind)
                .is_none()
        {
            None
        } else {
            Some(PathBuf::from(trimmed))
        };
        self.tools_settings
            .draft_config
            .set_tool_path(kind, next_path);
        self.tools_settings.recompute_dirty();
        cx.notify();
    }

    pub fn set_tool_configured_path(
        &mut self,
        kind: ToolKind,
        path: Option<PathBuf>,
        verify_now: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tools_settings.draft_config.set_tool_path(kind, path);
        let display = self.tools_settings.effective_input_value(kind);
        self.tools_settings
            .sync_single_input(kind, display, window, cx);
        self.tools_settings.recompute_dirty();
        cx.notify();

        if verify_now {
            self.verify_single_tool(kind, window, cx);
        }
    }

    pub fn select_tool_candidate(
        &mut self,
        kind: ToolKind,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_tool_configured_path(kind, Some(path), true, window, cx);
    }

    pub fn verify_single_tool(
        &mut self,
        kind: ToolKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let configured = self
            .tools_settings
            .draft_config
            .configured_path(kind)
            .map(Path::to_path_buf);

        // If user cleared the manual override back to empty, re-run full probe to re-resolve auto-discovered candidate.
        let Some(target_path) = configured else {
            self.start_toolchain_probe(window, cx);
            return;
        };

        if let Some(prev) = self.tools_settings.single_probe_cancels.remove(&kind) {
            prev.cancel();
        }
        let next_epoch = self
            .tools_settings
            .single_probe_epochs
            .get(&kind)
            .copied()
            .unwrap_or(0)
            .saturating_add(1);
        self.tools_settings
            .single_probe_epochs
            .insert(kind, next_epoch);

        let cancel = CancelToken::new();
        self.tools_settings
            .single_probe_cancels
            .insert(kind, cancel.clone());
        self.tools_settings.probing_single.insert(kind);

        let untrusted_ws = self.untrusted_workspace_root();
        let timeout = self.tools_settings.single_probe_timeout();
        let handle = self.runtime.handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let config = self.tools_settings.draft_config.clone();
        handle.spawn(async move {
            let cand = probe_single_tool_isolated(
                kind,
                target_path,
                ToolPathSource::ConfiguredManual,
                untrusted_ws.as_deref(),
                timeout,
                cancel,
            )
            .await;
            let installation =
                (kind == ToolKind::OpenOcd && cand.status.is_available()).then(|| {
                    build_openocd_installation(
                        &cand.path,
                        cand.version.as_deref().unwrap_or_default(),
                        &config,
                    )
                });
            let _ = tx.send((cand, installation));
        });

        let task = cx.spawn_in(window, async move |this, window| {
            let Ok((cand, installation)) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, window, cx| {
                let current_epoch = this
                    .tools_settings
                    .single_probe_epochs
                    .get(&kind)
                    .copied()
                    .unwrap_or(0);
                if current_epoch != next_epoch {
                    return;
                }
                this.tools_settings.probing_single.remove(&kind);
                this.tools_settings.single_probe_cancels.remove(&kind);
                this.tools_settings.single_probe_tasks.remove(&kind);

                let saved_ver = this
                    .tools_settings
                    .saved_config
                    .last_verified_version(kind)
                    .map(str::to_string);
                let drift = if cand.status.is_available() {
                    compute_version_drift(saved_ver.as_deref(), cand.version.as_deref())
                } else {
                    None
                };

                let probe_epoch = this.tools_settings.probe_epoch;
                let report = this.tools_settings.report.get_or_insert_with(|| {
                    ToolchainProbeReport::new(probe_epoch, current_unix_ms())
                });
                let entry = report
                    .entries
                    .entry(kind)
                    .or_insert_with(|| ToolDetectionEntry {
                        kind,
                        configured_path: Some(cand.path.clone()),
                        active: None,
                        candidates: Vec::new(),
                        version_drift: None,
                    });
                entry.configured_path = Some(cand.path.clone());
                entry.active = Some(cand.clone());
                entry.version_drift = drift;

                if kind == ToolKind::OpenOcd {
                    report.openocd = installation;
                }

                let cand_key = FilePathKey::from_path(&cand.path);
                if let Some(existing) = entry
                    .candidates
                    .iter_mut()
                    .find(|c| FilePathKey::from_path(&c.path) == cand_key)
                {
                    *existing = cand.clone();
                } else {
                    entry.candidates.insert(0, cand.clone());
                }

                if kind == ToolKind::ArmGcc && cand.status.is_available() {
                    let ver = cand
                        .version
                        .clone()
                        .unwrap_or_else(|| "unknown".to_string());
                    let pid = CompilerFamily::ArmGnu.build_local_profile_id(&ver, &cand.path);
                    let root_dir = infer_compiler_root_from_exe(&cand.path);
                    let spec = CompilerProfileSpec {
                        profile_id: pid.clone(),
                        family: CompilerFamily::ArmGnu,
                        root_dir,
                        compiler_c: cand.path.clone(),
                        compiler_cxx: None,
                        assembler: cand.path.clone(),
                        linker: cand.path.clone(),
                        objcopy_or_fromelf: None,
                        detected_version: ver,
                        raw_version_line: cand.version_line.clone().unwrap_or_default(),
                        system_include_dirs: Vec::new(),
                        source: cand.source,
                    };
                    report
                        .compiler_profiles
                        .retain(|p| FilePathKey::from_path(&p.compiler_c) != cand_key);
                    report.compiler_profiles.insert(0, spec);
                }

                if matches!(kind, ToolKind::ArmGcc | ToolKind::Ninja) {
                    this.sync_cmake_presets_for_active_toolchain(window, cx);
                }
                this.reconcile_lsp_session(false, cx);

                let log_msg = if cand.status.is_available() {
                    pinara_core::tr!(
                        "workbench.interaction.log_toolchain_verify_passed",
                        tool = kind.display_name(),
                        version = cand.version.as_deref().unwrap_or("?"),
                        path = cand.path.display()
                    )
                } else {
                    pinara_core::tr!(
                        "workbench.interaction.log_toolchain_verify_failed",
                        tool = kind.display_name(),
                        detail = cand.status.detail_message()
                    )
                };
                if cand.status.is_available() {
                    this.report_success(log_msg.clone());
                } else {
                    this.report_error(log_msg.clone());
                }
                this.push_log(log_msg);
                cx.notify();
            });
        });
        self.tools_settings.single_probe_tasks.insert(kind, task);
        cx.notify();
    }

    pub fn browse_tool_executable(
        &mut self,
        kind: ToolKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(
                pinara_core::tr!(
                    "workbench.interaction.prompt_select_tool_executable",
                    tool = kind.display_name()
                )
                .into(),
            ),
        });
        let view = cx.entity();
        cx.spawn_in(window, async move |_, window| {
            let path = prompt.await.ok()?.ok()??.into_iter().next()?;
            let _ = window.update(|window, cx| {
                view.update(cx, |this, cx| {
                    this.set_tool_configured_path(kind, Some(path), true, window, cx);
                });
            });
            Some(())
        })
        .detach();
    }

    pub fn browse_tool_search_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(
                pinara_core::tr!("workbench.interaction.prompt_select_tool_search_dir").into(),
            ),
        });
        let view = cx.entity();
        cx.spawn_in(window, async move |_, window| {
            let dir = prompt.await.ok()?.ok()??.into_iter().next()?;
            let _ = window.update(|window, cx| {
                view.update(cx, |this, cx| {
                    this.add_tool_search_dir(dir, window, cx);
                });
            });
            Some(())
        })
        .detach();
    }

    pub fn add_tool_search_dir(
        &mut self,
        dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = FilePathKey::from_path(&dir);
        let exists = self
            .tools_settings
            .draft_config
            .extra_search_dirs
            .iter()
            .any(|existing| FilePathKey::from_path(existing) == key);
        if !exists {
            self.tools_settings.draft_config.extra_search_dirs.push(dir);
            self.tools_settings.recompute_dirty();
            self.start_toolchain_probe(window, cx);
        }
    }

    pub fn remove_tool_search_dir(
        &mut self,
        idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if idx < self.tools_settings.draft_config.extra_search_dirs.len() {
            self.tools_settings
                .draft_config
                .extra_search_dirs
                .remove(idx);
            self.tools_settings.recompute_dirty();
            self.start_toolchain_probe(window, cx);
        }
    }

    pub fn set_tool_probe_timeout_secs(&mut self, secs: u64, cx: &mut Context<Self>) {
        self.tools_settings.draft_config.probe_timeout_secs = secs;
        self.tools_settings.recompute_dirty();
        cx.notify();
    }

    pub fn set_user_default_compiler_profile(
        &mut self,
        family: CompilerFamily,
        profile_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match profile_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            Some(pid) => {
                self.tools_settings
                    .draft_config
                    .default_profiles
                    .insert(family, pid);
            }
            None => {
                self.tools_settings
                    .draft_config
                    .default_profiles
                    .remove(&family);
            }
        }
        self.tools_settings.recompute_dirty();
        self.sync_cmake_presets_for_active_toolchain(window, cx);
        self.reconcile_lsp_session(false, cx);
        cx.notify();
    }

    pub fn browse_keil_mdk_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(
                pinara_core::tr!("workbench.interaction.prompt_select_keil_mdk_root").into(),
            ),
        });
        let view = cx.entity();
        cx.spawn_in(window, async move |_, window| {
            let dir = prompt.await.ok()?.ok()??.into_iter().next()?;
            let _ = window.update(|window, cx| {
                view.update(cx, |this, cx| {
                    this.set_keil_mdk_root(Some(dir), window, cx);
                });
            });
            Some(())
        })
        .detach();
    }

    pub fn set_keil_mdk_root(
        &mut self,
        root: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tools_settings.draft_config.keil_mdk_root = root;
        self.tools_settings.recompute_dirty();
        self.start_toolchain_probe(window, cx);
    }

    pub fn browse_manual_compiler_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(
                pinara_core::tr!("workbench.interaction.prompt_select_compiler_dir").into(),
            ),
        });
        let view = cx.entity();
        cx.spawn_in(window, async move |_, window| {
            let dir = prompt.await.ok()?.ok()??.into_iter().next()?;
            let _ = window.update(|window, cx| {
                view.update(cx, |this, cx| {
                    this.add_manual_compiler_path(dir, window, cx);
                });
            });
            Some(())
        })
        .detach();
    }

    pub fn add_manual_compiler_path(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = FilePathKey::from_path(&path);
        if !self
            .tools_settings
            .draft_config
            .manual_compiler_paths
            .iter()
            .any(|p| FilePathKey::from_path(p) == key)
        {
            self.tools_settings
                .draft_config
                .manual_compiler_paths
                .push(path);
            self.tools_settings.recompute_dirty();
            self.start_toolchain_probe(window, cx);
        }
    }

    pub fn browse_st_search_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(pinara_core::tr!("workbench.interaction.prompt_select_st_dir").into()),
        });
        let view = cx.entity();
        cx.spawn_in(window, async move |_, window| {
            let dir = prompt.await.ok()?.ok()??.into_iter().next()?;
            let _ = window.update(|window, cx| {
                view.update(cx, |this, cx| {
                    this.add_st_search_dir(dir, window, cx);
                });
            });
            Some(())
        })
        .detach();
    }

    pub fn add_st_search_dir(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let key = FilePathKey::from_path(&dir);
        if !self
            .tools_settings
            .draft_config
            .st_search_dirs
            .iter()
            .any(|p| FilePathKey::from_path(p) == key)
        {
            self.tools_settings.draft_config.st_search_dirs.push(dir);
            self.tools_settings.recompute_dirty();
            self.start_toolchain_probe(window, cx);
        }
    }

    pub fn remove_st_search_dir(
        &mut self,
        idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if idx < self.tools_settings.draft_config.st_search_dirs.len() {
            self.tools_settings.draft_config.st_search_dirs.remove(idx);
            self.tools_settings.recompute_dirty();
            self.start_toolchain_probe(window, cx);
        }
    }

    pub fn browse_cmsis_pack_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(
                pinara_core::tr!("workbench.interaction.prompt_select_cmsis_pack_root").into(),
            ),
        });
        let view = cx.entity();
        cx.spawn_in(window, async move |_, window| {
            let dir = prompt.await.ok()?.ok()??.into_iter().next()?;
            let _ = window.update(|window, cx| {
                view.update(cx, |this, cx| {
                    this.add_cmsis_pack_root(dir, window, cx);
                });
            });
            Some(())
        })
        .detach();
    }

    pub fn add_cmsis_pack_root(
        &mut self,
        dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = FilePathKey::from_path(&dir);
        if !self
            .tools_settings
            .draft_config
            .cmsis_pack_roots
            .iter()
            .any(|p| FilePathKey::from_path(p) == key)
        {
            self.tools_settings.draft_config.cmsis_pack_roots.push(dir);
            self.tools_settings.recompute_dirty();
            self.start_toolchain_probe(window, cx);
        }
    }

    pub fn remove_cmsis_pack_root(
        &mut self,
        idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if idx < self.tools_settings.draft_config.cmsis_pack_roots.len() {
            self.tools_settings
                .draft_config
                .cmsis_pack_roots
                .remove(idx);
            self.tools_settings.recompute_dirty();
            self.start_toolchain_probe(window, cx);
        }
    }

    /// Updates ONLY `family` and `preferred_version_prefix` on the target/project portable
    /// toolchain requirement, strictly preserving any existing `required_packs` (`T2-04` P2-5).
    pub fn update_project_toolchain_compiler_requirement(
        &mut self,
        target_name: Option<String>,
        family: Option<CompilerFamily>,
        preferred_version_prefix: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let implicit_family = if self.cmake_project.project_config.build.is_esp_idf() {
            CompilerFamily::EspIdfManaged
        } else {
            match self.active_build_provider() {
                Some(BuildProviderKind::EspIdf) => CompilerFamily::EspIdfManaged,
                Some(BuildProviderKind::KeilUvprojx) => {
                    match self.cmake_project.active_keil_target().map(|t| t.compiler) {
                        Some(KeilCompilerKind::Ac5) => CompilerFamily::KeilAc5,
                        _ => CompilerFamily::KeilAc6,
                    }
                }
                Some(BuildProviderKind::Cmake | BuildProviderKind::Makefile) | None => {
                    CompilerFamily::ArmGnu
                }
            }
        };
        let clean_target = target_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let inherited_sel =
            self.resolve_toolchain_for_target(clean_target.as_deref(), implicit_family);

        if let Some(target) = clean_target {
            let existing = self
                .cmake_project
                .project_config
                .build
                .target_toolchains
                .get(&target)
                .cloned();
            let preserved_packs = existing
                .as_ref()
                .map(|b| b.required_packs.clone())
                .unwrap_or_else(|| inherited_sel.requirement.required_packs.clone());
            let next_family = family
                .or_else(|| existing.as_ref().map(|b| b.family))
                .unwrap_or(inherited_sel.requirement.family);
            let next_prefix = preferred_version_prefix
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());

            if next_prefix.is_none() && preserved_packs.is_empty() && next_family == implicit_family
            {
                self.cmake_project
                    .project_config
                    .build
                    .target_toolchains
                    .remove(&target);
            } else {
                self.cmake_project
                    .project_config
                    .build
                    .target_toolchains
                    .insert(
                        target,
                        ProjectToolchainBinding {
                            family: next_family,
                            preferred_version_prefix: next_prefix,
                            required_packs: preserved_packs,
                        },
                    );
            }
        } else {
            let existing = self.cmake_project.project_config.build.toolchain.clone();
            let preserved_packs = existing
                .as_ref()
                .map(|b| b.required_packs.clone())
                .unwrap_or_else(|| inherited_sel.requirement.required_packs.clone());
            let next_family = family
                .or_else(|| existing.as_ref().map(|b| b.family))
                .unwrap_or(inherited_sel.requirement.family);
            let next_prefix = preferred_version_prefix
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());

            if next_prefix.is_none() && preserved_packs.is_empty() && next_family == implicit_family
            {
                self.cmake_project.project_config.build.toolchain = None;
            } else {
                self.cmake_project.project_config.build.toolchain = Some(ProjectToolchainBinding {
                    family: next_family,
                    preferred_version_prefix: next_prefix,
                    required_packs: preserved_packs,
                });
            }
        }

        self.cmake_project.recompute_dirty();
        self.sync_cmake_presets_for_active_toolchain(window, cx);
        self.refresh_derived_clangd_database_if_trusted(window, cx);
        cx.notify();
    }

    /// Sets a portable project toolchain requirement in `.pinara/project.toml` draft (no local paths!).
    #[allow(dead_code)]
    pub fn set_project_toolchain_requirement(
        &mut self,
        target_name: Option<String>,
        binding: Option<ProjectToolchainBinding>,
        cx: &mut Context<Self>,
    ) {
        if let Some(target) = target_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            match binding {
                Some(b) => {
                    self.cmake_project
                        .project_config
                        .build
                        .target_toolchains
                        .insert(target, b);
                }
                None => {
                    self.cmake_project
                        .project_config
                        .build
                        .target_toolchains
                        .remove(&target);
                }
            }
        } else {
            self.cmake_project.project_config.build.toolchain = binding;
        }
        self.cmake_project.recompute_dirty();
        self.reconcile_lsp_session(false, cx);
        cx.notify();
    }

    /// Selects a machine-local `CompilerProfileSpec::profile_id` for `target_name` (or project default)
    /// and persists it strictly via the single authoritative `.pinara/local.toml` store
    /// (never polluting `.pinara/project.toml`).
    pub fn select_target_local_toolchain_profile(
        &mut self,
        target_name: Option<String>,
        profile_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.is_none() {
            return;
        }
        self.cmake_project
            .local_config
            .set_profile_for_target(target_name.as_deref(), profile_id);
        self.cmake_project.toolchain_verification = None;
        self.cmake_project.recompute_dirty();
        self.sync_cmake_presets_for_active_toolchain(window, cx);
        self.refresh_derived_clangd_database_if_trusted(window, cx);
        self.save_local_project_config_inner(true, window, cx);
    }

    pub fn save_tools_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tools_settings.saving {
            return;
        }

        let mut config_to_save = self.tools_settings.draft_config.clone();
        if let Some(report) = &self.tools_settings.report {
            for &kind in ToolKind::ALL {
                if let Some(entry) = report.entry(kind)
                    && let Some(active) = &entry.active
                    && active.status.is_available()
                {
                    let matches_draft = match config_to_save.configured_path(kind) {
                        Some(cfg_p) => {
                            FilePathKey::from_path(cfg_p) == FilePathKey::from_path(&active.path)
                        }
                        None => true,
                    };
                    if matches_draft {
                        config_to_save.record_verified_version(
                            kind,
                            active.version.clone(),
                            active.version_line.clone(),
                        );
                    }
                }
            }
        }

        self.tools_settings.saving = true;
        self.status_notice =
            pinara_core::tr!("workbench.interaction.status_saving_tools_config").to_string();
        cx.notify();

        let store = self.tools_settings.store.clone();
        let cfg_clone = config_to_save.clone();
        let handle = self.runtime.handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.spawn(async move {
            let res = store.save(&cfg_clone).await;
            let _ = tx.send(res);
        });

        let io_id = self.alloc_io_task_id();
        let task = cx.spawn_in(window, async move |this, window| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, _window, cx| {
                this.io_tasks.remove(&io_id);
                this.tools_settings.saving = false;
                match result {
                    Ok(saved_path) => {
                        let esp_changed = this.tools_settings.saved_config.esp_idf_installation
                            != config_to_save.esp_idf_installation;
                        let cubemx_changed = this.tools_settings.saved_config.cubemx_path
                            != config_to_save.cubemx_path;
                        this.tools_settings.saved_config = config_to_save.clone();
                        this.tools_settings.draft_config = config_to_save;
                        if cubemx_changed {
                            this.probe_cubemx_installation(_window, cx);
                        }
                        if esp_changed {
                            if this.is_workflow_running()
                                && this.cmake_project.project_config.build.is_esp_idf()
                            {
                                this.on_workflow_target_switched_mid_run(cx);
                            }
                            this.on_project_selection_mutated();
                            this.tools_settings.esp_idf.sdk = None;
                            this.sync_esp_build_dir(_window, cx);
                            this.start_toolchain_probe(_window, cx);
                        }
                        this.tools_settings.config_existed_on_disk = true;
                        this.tools_settings.migrated_from_schema = None;
                        this.tools_settings.config_load_error = None;
                        this.tools_settings.recompute_dirty();
                        if let Some(report) = this.tools_settings.report.as_mut() {
                            for entry in report.entries.values_mut() {
                                entry.version_drift = None;
                            }
                        }
                        this.report_success(
                            pinara_core::tr!("workbench.interaction.status_tools_config_saved")
                                .to_string(),
                        );
                        this.push_log(pinara_core::tr!(
                            "workbench.interaction.log_tools_config_saved",
                            path = saved_path.display()
                        ));
                    }
                    Err(err) => {
                        let msg = pinara_core::tr!(
                            "workbench.interaction.status_save_tools_config_failed",
                            err = &err
                        );
                        this.report_error(msg.clone());
                        this.push_log(pinara_core::tr!(
                            "workbench.interaction.log_error_message",
                            msg = &msg
                        ));
                    }
                }
                cx.notify();
            });
        });
        self.io_tasks.insert(io_id, task);
    }

    // -------------------------------------------------------------------------
    // CMake Presets & File API Project Model (M2 / B-01)
    // -------------------------------------------------------------------------

    pub fn workspace_root_path(&self) -> Option<&Path> {
        self.workspace.as_ref().map(|w| w.root_path.as_path())
    }

    pub fn open_cmake_project_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.settings_ui.config.embedded_module_enabled {
            return;
        }
        self.sidebar_visible = true;
        self.sidebar_view = SidebarView::Cmake;
        if self.workspace.is_some()
            && self.cmake_project.presets.is_none()
            && !self.cmake_project.inspecting
        {
            self.refresh_cmake_workspace_readonly(window, cx);
        }
        if self.workspace.is_some()
            && !self.cmake_project.project_config.build.is_esp_idf()
            && self.flash_panel.probes.inventory.is_none()
        {
            self.refresh_probes(cx);
        }
        cx.notify();
    }

    pub fn close_cmake_project_panel(&mut self, cx: &mut Context<Self>) {
        if self.sidebar_view == SidebarView::Cmake {
            self.sidebar_view = SidebarView::Files;
            cx.notify();
        }
    }

    pub fn toggle_cmake_project_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sidebar_visible && self.sidebar_view == SidebarView::Cmake {
            self.close_cmake_project_panel(cx);
        } else {
            self.open_cmake_project_panel(window, cx);
        }
    }

    /// Runs a strictly read-only inspection of `.pinara/project.toml`, `CMakePresets.json` /
    /// `CMakeUserPresets.json`, and any already-present `client-pinara` File API reply.
    /// Never executes CMake or arbitrary scripts.
    pub fn refresh_cmake_workspace_readonly(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refresh_cmake_workspace_readonly_headless(cx);
    }

    pub(crate) fn refresh_cmake_workspace_readonly_headless(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.workspace.as_ref().map(|w| w.root_path.clone()) else {
            return;
        };

        if let Some(prev) = self.cmake_project.active_inspect_cancel.take() {
            prev.cancel();
        }
        self.cmake_project.inspect_epoch = self.cmake_project.inspect_epoch.saturating_add(1);
        let inspect_epoch = self.cmake_project.inspect_epoch;
        let ws_epoch = self.workspace_epoch;
        let cancel = CancelToken::new();
        self.cmake_project.active_inspect_cancel = Some(cancel.clone());
        self.cmake_project.inspecting = true;
        self.cmake_project.file_api_error = None;
        cx.notify();

        let handle = self.runtime.handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let sdk = self.tools_settings.esp_idf.sdk.clone();
        let explicit_override = self
            .cmake_project
            .explicit_entry_override
            .clone()
            .or_else(|| self.cmake_project.active_entry.clone());
        let preserve_selection = explicit_override.as_ref().is_some_and(|entry| {
            self.cmake_project.project_config.build.provider_kind() == Some(entry.provider)
                && entry.matches_project_file(Path::new(
                    self.cmake_project
                        .project_config
                        .build
                        .project_file
                        .as_deref()
                        .unwrap_or_else(|| entry.provider.default_project_file()),
                ))
        });
        let resolve_ctx = self.build_cmake_toolchain_resolve_context();
        let inspect_started_probe_ts = self
            .tools_settings
            .report
            .as_ref()
            .map(|r| r.probed_unix_ms);
        handle.spawn(async move {
            let res = inspect_workspace_project_with_context(
                root,
                explicit_override,
                sdk.as_ref(),
                resolve_ctx,
                cancel,
            )
            .await;
            let _ = tx.send(res);
        });

        let task = cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.workspace_epoch != ws_epoch
                    || this.cmake_project.inspect_epoch != inspect_epoch
                {
                    return;
                }
                this.cmake_project.inspecting = false;
                this.cmake_project.active_inspect_cancel = None;

                match result {
                    Ok(mut info) => {
                        let saved_project_config = if info.project_config_existed {
                            info.cmake.project_config.clone()
                        } else if this.cmake_project.presets.is_some() {
                            this.cmake_project.saved_project_config.clone()
                        } else {
                            info.project_config.clone()
                        };
                        let mut needs_preset_sync = false;
                        if preserve_selection {
                            info.project_config.build.provider =
                                this.cmake_project.project_config.build.provider.clone();
                            info.project_config.build.project_file =
                                this.cmake_project.project_config.build.project_file.clone();
                            info.project_config.build.target = this
                                .cmake_project
                                .project_config
                                .build
                                .target
                                .clone()
                                .or(info.project_config.build.target);
                            info.selected_keil_target = this
                                .cmake_project
                                .selected_keil_target
                                .clone()
                                .or(info.selected_keil_target);
                            info.selected_makefile_goal = this
                                .cmake_project
                                .selected_makefile_goal
                                .clone()
                                .or(info.selected_makefile_goal);
                            if let Some(preset) = this.cmake_project.selected_preset.clone()
                                && info.cmake.selected_preset.as_ref() != Some(&preset)
                            {
                                info.cmake.selected_preset = Some(preset.clone());
                                info.project_config.build.configure_preset = Some(preset);
                                info.cmake.effective_build_dir = None;
                                info.cmake.cached_file_api = None;
                                needs_preset_sync = true;
                            }
                            if info.cached_derived_compile_db.as_ref().is_some_and(|db| {
                                Some(db.target_identity.target_key.as_str())
                                    != info.project_config.build.target.as_deref()
                            }) {
                                info.cached_derived_compile_db = None;
                            }
                        }
                        let visible_count = info.cmake.presets.visible_configure_presets().len();
                        let configured_target =
                            info.project_config.build.target.clone().or_else(|| {
                                if preserve_selection {
                                    this.cmake_project.selected_target.clone()
                                } else {
                                    None
                                }
                            });
                        this.serial_panel
                            .apply_project_settings(info.project_config.serial.as_ref());
                        this.cmake_project.discovered_entries = info.discovered_entries;
                        this.cmake_project.active_entry = info.active_entry;
                        if let Some(entry) = this.cmake_project.active_entry.clone() {
                            this.cmake_project.explicit_entry_override = Some(entry);
                        }
                        this.cmake_project.ambiguous_entries = info.ambiguous_entries;
                        this.cmake_project.entry_selection_missing = info.entry_selection_missing;

                        let preserve_unsaved_local = this.cmake_project.local_config_dirty
                            || this.cmake_project.saving_local_config;
                        this.cmake_project.saved_local_config = info.local_config.clone();
                        if !preserve_unsaved_local {
                            this.cmake_project.local_config = info.local_config;
                        }
                        this.cmake_project.local_config_existed = info.local_config_existed;
                        this.cmake_project.local_config_error = info.local_config_error;

                        this.cmake_project.keil_project = info.keil_project;
                        this.cmake_project.keil_parse_error = info.keil_parse_error;
                        this.cmake_project.selected_keil_target = info.selected_keil_target;

                        this.cmake_project.makefile_project = info.makefile_project;
                        this.cmake_project.makefile_parse_error = info.makefile_parse_error;
                        this.cmake_project.selected_makefile_goal = info.selected_makefile_goal;

                        this.cmake_project.derived_compile_db = info.cached_derived_compile_db;
                        this.lsp_state.editor_compile_db = info.editor_compile_db;
                        this.cmake_project.derived_db_error = None;

                        let preserve_unsaved_device_sections = !info.project_config_existed
                            && (this.cmake_project.project_config_dirty
                                || this.cmake_project.saving_project_config);
                        let unsaved_device = this.cmake_project.project_config.device.clone();
                        let unsaved_flash = this.cmake_project.project_config.flash.clone();
                        let unsaved_debug = this.cmake_project.project_config.debug.clone();
                        let unsaved_serial = this.cmake_project.project_config.serial.clone();

                        this.cmake_project.saved_project_config = saved_project_config;
                        this.cmake_project.project_config = info.project_config;
                        if preserve_unsaved_device_sections {
                            if this.cmake_project.project_config.device.is_none() {
                                this.cmake_project.project_config.device = unsaved_device;
                            }
                            if this.cmake_project.project_config.flash.is_none() {
                                this.cmake_project.project_config.flash = unsaved_flash;
                            }
                            if this.cmake_project.project_config.debug.is_none() {
                                this.cmake_project.project_config.debug = unsaved_debug;
                            }
                            if this.cmake_project.project_config.serial.is_none() {
                                this.cmake_project.project_config.serial = unsaved_serial;
                            }
                        }
                        this.cmake_project.project_config_existed = info.project_config_existed;
                        this.cmake_project.project_config_error = info.project_config_error;
                        this.cmake_project.presets = Some(info.cmake.presets);
                        this.cmake_project.selected_preset = info.cmake.selected_preset.clone();
                        this.cmake_project.effective_build_dir = info.cmake.effective_build_dir;
                        this.cmake_project.file_api_error = info.cmake.cached_file_api_error;
                        if let Some(err) = &this.cmake_project.file_api_error {
                            this.notices.warning(pinara_core::tr!(
                                "panels.cmake.alert_file_api_warning",
                                err = err
                            ));
                        }
                        this.cmake_project.detected_toolchain_files =
                            info.cmake.detected_toolchain_files;

                        if let Some(snap) = info.cmake.cached_file_api {
                            let resolved_target = snap
                                .resolve_selected_target(configured_target.as_deref())
                                .map(|t| t.name.clone())
                                .or(configured_target);
                            this.cmake_project.selected_target = resolved_target;
                            this.cmake_project.file_api = Some(snap);
                        } else {
                            this.cmake_project.selected_target = configured_target;
                            this.cmake_project.file_api = None;
                        }
                        this.sync_esp_build_dir_headless(cx);
                        if needs_preset_sync
                            || this
                                .tools_settings
                                .report
                                .as_ref()
                                .map(|r| r.probed_unix_ms)
                                != inspect_started_probe_ts
                        {
                            this.sync_cmake_presets_for_active_toolchain_headless(cx);
                        }
                        this.refresh_derived_clangd_database_if_trusted_headless(cx);

                        if matches!(
                            this.cmake_project.active_provider_kind(),
                            Some(BuildProviderKind::Cmake | BuildProviderKind::EspIdf) | None
                        ) && this
                            .cmake_project
                            .project_config
                            .build
                            .configure_preset
                            .is_none()
                            && let Some(p) = &this.cmake_project.selected_preset
                        {
                            this.cmake_project.project_config.build.configure_preset =
                                Some(p.clone());
                        }
                        this.cmake_project.recompute_dirty();
                        crate::panels::cmake_project::notify_cmake_issues(this);

                        if std::mem::replace(
                            &mut this.cmake_project.persist_project_config_after_inspect,
                            false,
                        ) && this.cmake_project.active_entry.is_some()
                            && !this.cmake_project.ambiguous_entries
                        {
                            this.save_project_config_headless(cx);
                        }

                        if let Some(err) = &this.cmake_project.project_config_error {
                            this.push_log(pinara_core::tr!(
                                "workbench.build.cmake_project_config_read_error",
                                err = err
                            ));
                        }
                        if visible_count > 0 {
                            let selected = this
                                .cmake_project
                                .selected_preset
                                .as_deref()
                                .unwrap_or_else(|| pinara_core::tr!("workbench.build.none"));
                            this.push_log(pinara_core::tr!(
                                "workbench.build.cmake_readonly_scan_found",
                                count = visible_count,
                                selected = selected
                            ));
                        }
                    }
                    Err(PinaraError::Cancelled(_)) => {}
                    Err(err) => {
                        this.cmake_project.file_api_error = Some(err.to_string());
                        if let Some(err) = &this.cmake_project.file_api_error {
                            this.notices.warning(pinara_core::tr!(
                                "panels.cmake.alert_file_api_warning",
                                err = err
                            ));
                        }
                        this.push_log(pinara_core::tr!(
                            "workbench.build.cmake_readonly_scan_failed",
                            err = err
                        ));
                        this.reconcile_lsp_session(false, cx);
                    }
                }
                cx.notify();
                this.drain_deferred_cubemx_regeneration_headless(cx);
            });
        });
        self.cmake_project.inspect_task = task;
    }

    /// Asynchronously re-expands `CMakePresets.json` / `CMakeUserPresets.json` using the active
    /// Target's `ResolvedGnuToolchain`, resolves `effective_build_dir` off the UI thread, and
    /// refreshes any cached `client-pinara` File API reply (`P1-2` / `P2-6`).
    pub fn sync_cmake_presets_for_active_toolchain(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_cmake_presets_for_active_toolchain_headless(cx);
    }

    fn sync_cmake_presets_for_active_toolchain_headless(&mut self, cx: &mut Context<Self>) {
        let Some(source_dir) = self.workspace.as_ref().map(|w| w.root_path.clone()) else {
            return;
        };
        if self.cmake_project.inspecting {
            return;
        }
        if self.cmake_project.project_config.build.is_esp_idf() {
            self.cmake_project.effective_build_dir = self
                .cmake_project
                .active_configure_preset()
                .and_then(|p| p.binary_dir.clone());
            return;
        }

        self.cmake_project.preset_sync_epoch =
            self.cmake_project.preset_sync_epoch.saturating_add(1);
        let sync_epoch = self.cmake_project.preset_sync_epoch;
        let ws_epoch = self.workspace_epoch;
        let selected_preset_hint = self.cmake_project.selected_preset.clone().or_else(|| {
            self.cmake_project
                .project_config
                .build
                .configure_preset
                .clone()
        });
        let gnu_tc = self.resolved_gnu_toolchain_for_cmake();

        let handle = self.runtime.handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.spawn(async move {
            let res = resolve_presets_and_build_dir_for_toolchain(
                source_dir,
                selected_preset_hint,
                gnu_tc,
            )
            .await;
            let _ = tx.send(res);
        });

        let io_id = self.alloc_io_task_id();
        let task = cx.spawn(async move |this, cx| {
            let Ok(res) = rx.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.io_tasks.remove(&io_id);
                if this.workspace_epoch != ws_epoch
                    || this.cmake_project.preset_sync_epoch != sync_epoch
                    || this.cmake_project.inspecting
                    || this.cmake_project.configuring
                {
                    return;
                }
                match res {
                    Ok((presets, selected_preset, effective_build_dir, cached_snap, snap_err)) => {
                        this.cmake_project.presets = Some(presets);
                        if this.cmake_project.selected_preset.is_some()
                            && this.cmake_project.selected_preset != selected_preset
                        {
                            this.cmake_project.effective_build_dir = None;
                            this.cmake_project.file_api = None;
                            this.reconcile_lsp_session(false, cx);
                            cx.notify();
                            return;
                        }
                        this.cmake_project.selected_preset = selected_preset;
                        this.cmake_project.effective_build_dir = effective_build_dir;
                        this.cmake_project.file_api_error = snap_err;
                        if let Some(err) = &this.cmake_project.file_api_error {
                            this.notices.warning(pinara_core::tr!(
                                "panels.cmake.alert_file_api_warning",
                                err = err
                            ));
                        }
                        if let Some(snap) = cached_snap {
                            let cur_target = this.cmake_project.selected_target.clone();
                            let resolved = snap
                                .resolve_selected_target(cur_target.as_deref())
                                .map(|t| t.name.clone())
                                .or(cur_target);
                            this.cmake_project.selected_target = resolved;
                            this.cmake_project.file_api = Some(snap);
                        } else {
                            this.cmake_project.file_api = None;
                        }
                        this.reconcile_lsp_session(false, cx);
                    }
                    Err(err) => {
                        this.cmake_project.file_api_error = Some(err.to_string());
                        if let Some(err) = &this.cmake_project.file_api_error {
                            this.notices.warning(pinara_core::tr!(
                                "panels.cmake.alert_file_api_warning",
                                err = err
                            ));
                        }
                    }
                }
                cx.notify();
            });
        });
        self.io_tasks.insert(io_id, task);
    }

    pub fn select_cmake_preset(
        &mut self,
        preset_name: String,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_cmake_preset_headless(preset_name, cx);
    }

    pub(crate) fn select_cmake_preset_headless(
        &mut self,
        preset_name: String,
        cx: &mut Context<Self>,
    ) {
        let Some(preset) = self
            .cmake_project
            .presets
            .as_ref()
            .and_then(|c| c.find_configure_preset(&preset_name))
            .cloned()
        else {
            return;
        };
        if !preset.is_selectable() {
            return;
        }

        // Cancel any in-flight configure/build and immediately clear stale targets from previous preset.
        let preset_changed =
            self.cmake_project.selected_preset.as_deref() != Some(preset.name.as_str());
        if preset_changed {
            if self.is_workflow_running() {
                self.on_workflow_target_switched_mid_run(cx);
            }
            self.on_project_selection_mutated();
        }
        if self.build_panel.running || self.build_panel.pending_build_after_save.is_some() {
            self.cancel_build_with_reason(
                pinara_core::tr!(
                    "workbench.build.build_cancelled_preset_switch",
                    preset = &preset.name
                ),
                cx,
            );
        }
        if let Some(cancel) = self.cmake_project.active_configure_cancel.take() {
            cancel.cancel();
        }
        if let Some(nav_cancel) = self.build_panel.symbol_nav_cancel.take() {
            nav_cancel.cancel();
        }
        self.build_panel.symbol_nav_generation =
            self.build_panel.symbol_nav_generation.saturating_add(1);
        self.build_panel.memory_details_expanded = false;
        self.cmake_project.configure_epoch = self.cmake_project.configure_epoch.saturating_add(1);
        self.cmake_project.preset_sync_epoch =
            self.cmake_project.preset_sync_epoch.saturating_add(1);
        self.cmake_project.configuring = false;
        self.cmake_project.selected_preset = Some(preset.name.clone());
        self.cmake_project.project_config.build.configure_preset = Some(preset.name.clone());
        self.cmake_project.effective_build_dir = preset.binary_dir.clone();
        self.cmake_project.file_api = None;
        self.cmake_project.file_api_error = None;
        self.cmake_project.last_configure_error = None;
        self.cmake_project.recompute_dirty();
        self.reconcile_lsp_session(false, cx);
        cx.notify();

        let Some(source_dir) = self.workspace.as_ref().map(|w| w.root_path.clone()) else {
            return;
        };
        let is_esp = self.cmake_project.project_config.build.is_esp_idf();
        let gnu_tc = (!is_esp).then(|| self.resolved_gnu_toolchain_for_cmake());

        let ws_epoch = self.workspace_epoch;
        let selected_name = preset.name.clone();
        let configure_epoch = self.cmake_project.configure_epoch;
        let sync_epoch = self.cmake_project.preset_sync_epoch;
        let sel_epoch = self.cmake_project.selection_epoch;
        let handle = self.runtime.handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.spawn(async move {
            if let Some(tc) = gnu_tc {
                let res = resolve_presets_and_build_dir_for_toolchain(
                    source_dir,
                    Some(selected_name.clone()),
                    tc,
                )
                .await;
                let _ = tx.send(res.map(|(p, selected, bdir, snap, err)| {
                    if selected.as_deref() == Some(selected_name.as_str()) {
                        (Some(p), bdir, snap, err)
                    } else {
                        (Some(p), None, None, err)
                    }
                }));
            } else {
                let bdir = preset.binary_dir.clone();
                let snap_res = match &bdir {
                    Some(dir) => {
                        pinara_engine::cmake::read_file_api_reply(
                            &source_dir,
                            dir,
                            Some(selected_name),
                        )
                        .await
                    }
                    None => Ok(None),
                };
                let _ = tx.send(match snap_res {
                    Ok(snap) => Ok((None, bdir, snap, None)),
                    Err(e) => Ok((None, bdir, None, Some(e.to_string()))),
                });
            }
        });

        let io_id = self.alloc_io_task_id();
        let expected_preset = preset.name;
        let task = cx.spawn(async move |this, cx| {
            let Ok(res) = rx.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.io_tasks.remove(&io_id);
                if this.workspace_epoch != ws_epoch
                    || this.cmake_project.configure_epoch != configure_epoch
                    || this.cmake_project.preset_sync_epoch != sync_epoch
                    || this.cmake_project.selection_epoch != sel_epoch
                    || this.cmake_project.selected_preset.as_deref()
                        != Some(expected_preset.as_str())
                {
                    return;
                }
                match res {
                    Ok((maybe_presets, eff_dir, maybe_snap, maybe_err)) => {
                        if let Some(presets) = maybe_presets {
                            this.cmake_project.presets = Some(presets);
                        }
                        this.cmake_project.effective_build_dir = eff_dir;
                        this.cmake_project.file_api_error = maybe_err;
                        if let Some(err) = &this.cmake_project.file_api_error {
                            this.notices.warning(pinara_core::tr!(
                                "panels.cmake.alert_file_api_warning",
                                err = err
                            ));
                        }
                        if let Some(snap) = maybe_snap {
                            let configured_target = this.cmake_project.selected_target.clone();
                            let resolved_target = snap
                                .resolve_selected_target(configured_target.as_deref())
                                .map(|t| t.name.clone())
                                .or(configured_target);
                            this.cmake_project.selected_target = resolved_target.clone();
                            if let Some(t) = resolved_target {
                                this.cmake_project.project_config.build.target = Some(t);
                                this.cmake_project.recompute_dirty();
                            }
                            this.notices.success(pinara_core::tr!(
                                "workbench.build.cmake_preset_reply_loaded",
                                preset = &expected_preset,
                                index_file = &snap.index_file
                            ));
                            this.cmake_project.file_api = Some(snap);
                        } else if this.cmake_project.file_api_error.is_none() {
                            this.notices.warning(pinara_core::tr!(
                                "workbench.build.cmake_preset_no_reply",
                                preset = expected_preset
                            ));
                        }
                    }
                    Err(err) => {
                        this.cmake_project.file_api_error = Some(err.to_string());
                        if let Some(err) = &this.cmake_project.file_api_error {
                            this.notices.warning(pinara_core::tr!(
                                "panels.cmake.alert_file_api_warning",
                                err = err
                            ));
                        }
                    }
                }
                this.reconcile_lsp_session(false, cx);
                cx.notify();
            });
        });
        self.io_tasks.insert(io_id, task);
    }

    pub fn select_cmake_target(
        &mut self,
        target_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let known_in_snap = self
            .cmake_project
            .file_api
            .as_ref()
            .is_some_and(|snap| snap.resolve_selected_target(Some(&target_name)).is_some());
        let known_in_bindings = self
            .cmake_project
            .project_config
            .build
            .target_toolchains
            .contains_key(&target_name)
            || self
                .cmake_project
                .local_config
                .target_toolchain_profiles
                .contains_key(&target_name);
        if self.cmake_project.file_api.is_some() && !known_in_snap && !known_in_bindings {
            return;
        }
        let target_changed =
            self.cmake_project.selected_target.as_deref() != Some(target_name.as_str());
        if target_changed {
            if self.is_workflow_running() {
                self.on_workflow_target_switched_mid_run(cx);
            }
            self.on_project_selection_mutated();
        }
        if self.build_panel.running || self.build_panel.pending_build_after_save.is_some() {
            self.cancel_build_with_reason(
                pinara_core::tr!(
                    "workbench.build.build_cancelled_target_switch",
                    target = &target_name
                ),
                cx,
            );
        }
        if let Some(nav_cancel) = self.build_panel.symbol_nav_cancel.take() {
            nav_cancel.cancel();
        }
        self.build_panel.symbol_nav_generation =
            self.build_panel.symbol_nav_generation.saturating_add(1);
        self.build_panel.memory_details_expanded = false;
        self.cmake_project.selected_target = Some(target_name.clone());
        self.cmake_project.project_config.build.target = Some(target_name.clone());
        self.cmake_project.toolchain_verification = None;
        self.cmake_project.recompute_dirty();
        self.notices.success(pinara_core::tr!(
            "workbench.build.cmake_target_selected",
            target = &target_name
        ));
        self.sync_cmake_presets_for_active_toolchain(window, cx);
        self.reconcile_lsp_session(false, cx);
        cx.notify();
    }

    /// Generates a reviewable preview for creating or structurally merging `CMakePresets.json`.
    /// Never writes to disk until `confirm_write_minimal_cmake_presets` is explicitly called.
    pub fn preview_minimal_cmake_presets(
        &mut self,
        preset_name: &str,
        build_type: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(source_dir) = self.workspace.as_ref().map(|w| w.root_path.clone()) else {
            return;
        };
        let spec = suggest_minimal_preset_spec(
            &source_dir,
            preset_name,
            build_type,
            &self.cmake_project.detected_toolchain_files,
        );
        match preview_minimal_presets(&source_dir, &spec) {
            Ok(preview) => {
                self.cmake_project.last_configure_error = None;
                self.notices.success(pinara_core::tr!(
                    "workbench.build.cmake_presets_preview_ready",
                    preset = preset_name
                ));
                self.cmake_project.preset_draft_preview = Some(preview);
            }
            Err(err) => {
                self.cmake_project.preset_draft_preview = None;
                self.cmake_project.last_configure_error = Some(err.to_string());
                if let Some(err) = &self.cmake_project.last_configure_error {
                    self.notices.error(err.clone());
                }
            }
        }
        cx.notify();
    }

    pub fn dismiss_minimal_preset_preview(&mut self, cx: &mut Context<Self>) {
        self.cmake_project.preset_draft_preview = None;
        cx.notify();
    }

    /// Atomically writes the user-confirmed minimal `CMakePresets.json` preview and reloads presets.
    pub fn confirm_write_minimal_cmake_presets(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(preview) = self.cmake_project.preset_draft_preview.clone() else {
            return;
        };
        if self.cmake_project.writing_presets {
            return;
        }

        let ws_epoch = self.workspace_epoch;
        self.cmake_project.writing_presets = true;
        cx.notify();

        let handle = self.runtime.handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.spawn(async move {
            let res = write_minimal_presets_atomic(&preview).await;
            let refreshed = if matches!(&res, Err(PinaraError::ExternalFileModified { .. })) {
                preview
                    .target_path
                    .parent()
                    .map(|source_dir| preview_minimal_presets(source_dir, &preview.spec))
            } else {
                None
            };
            let _ = tx.send((preview, res, refreshed));
        });

        let io_id = self.alloc_io_task_id();
        let task = cx.spawn_in(window, async move |this, window| {
            let Ok((preview, result, refreshed)) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, window, cx| {
                this.io_tasks.remove(&io_id);
                if this.workspace_epoch != ws_epoch {
                    return;
                }
                this.cmake_project.writing_presets = false;
                if this.cmake_project.preset_draft_preview.as_ref() != Some(&preview) {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(path) => {
                        this.cmake_project.preset_draft_preview = None;
                        this.cmake_project.last_configure_error = None;
                        let notice = pinara_core::tr!(
                            "workbench.build.cmake_presets_written",
                            path = path.display(),
                            presets = preview.added_preset_names.join(", ")
                        );
                        this.report_success(notice.clone());
                        this.push_log(format!("[CMake] {notice}"));
                        this.refresh_cmake_workspace_readonly(window, cx);
                    }
                    Err(PinaraError::ExternalFileModified { .. }) => {
                        let msg = match refreshed {
                            Some(Ok(fresh_preview)) => {
                                this.cmake_project.preset_draft_preview = Some(fresh_preview);
                                pinara_core::tr!("workbench.build.cmake_presets_changed_refreshed")
                                    .to_string()
                            }
                            Some(Err(err)) => {
                                this.cmake_project.preset_draft_preview = None;
                                pinara_core::tr!(
                                    "workbench.build.cmake_presets_changed_refresh_failed",
                                    err = err
                                )
                            }
                            None => {
                                this.cmake_project.preset_draft_preview = None;
                                pinara_core::tr!("workbench.build.cmake_presets_changed_regenerate")
                                    .to_string()
                            }
                        };
                        this.cmake_project.last_configure_error = Some(msg.clone());
                        this.notices.error(msg.clone());
                        this.push_log(format!("[CMake] {msg}"));
                    }
                    Err(err) => {
                        let msg = pinara_core::tr!(
                            "workbench.build.cmake_presets_write_failed",
                            err = err
                        );
                        this.cmake_project.last_configure_error = Some(msg.clone());
                        this.notices.error(msg.clone());
                        this.push_log(pinara_core::tr!("workbench.build.log_error", msg = msg));
                    }
                }
                cx.notify();
            });
        });
        self.io_tasks.insert(io_id, task);
    }

    fn sync_esp_build_dir(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.sync_esp_build_dir_headless(cx);
    }

    fn sync_esp_build_dir_headless(&mut self, cx: &mut Context<Self>) {
        if !self.cmake_project.project_config.build.is_esp_idf() {
            return;
        }
        let Some(root) = self
            .workspace_root_path()
            .map(pinara_core::strip_windows_verbatim_prefix)
        else {
            return;
        };
        let dir = self
            .tools_settings
            .esp_idf
            .sdk
            .as_ref()
            .map(|sdk| sdk.build_dir(&root));
        let Some(preset) = self
            .cmake_project
            .presets
            .as_mut()
            .and_then(|c| c.configure_presets.first_mut())
        else {
            return;
        };
        if preset.binary_dir != dir {
            preset.binary_dir = dir.clone();
            self.cmake_project.effective_build_dir = dir;
            let name = preset.name.clone();
            self.select_cmake_preset_headless(name, cx);
            self.build_panel.reset_for_workspace();
        }
    }

    pub(crate) fn selected_esp_sdk(&self) -> Result<EspIdf, &'static str> {
        self.tools_settings
            .esp_idf
            .sdk
            .clone()
            .ok_or(pinara_core::tr!("workbench.build.esp_env_missing"))
    }

    pub(crate) fn build_frontend(&self) -> Result<BuildFrontend, &'static str> {
        if self.cmake_project.project_config.build.is_esp_idf() {
            self.selected_esp_sdk().map(BuildFrontend::EspIdf)
        } else {
            let cmake_exe = self
                .resolved_provider_toolchains()
                .cmake_executable
                .or_else(|| self.ready_tool_path(ToolKind::Cmake))
                .ok_or(pinara_core::tr!("workbench.build.cmake_executable_missing"))?;
            Ok(BuildFrontend::cmake_with_toolchain(
                cmake_exe,
                self.resolved_gnu_toolchain_for_cmake(),
            ))
        }
    }

    /// Trust the project and configure the selected frontend for the CMake File API.
    pub fn trust_and_configure_cmake(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.invalidate_pending_trust_requests();
        let Some((ws_id, source_dir)) = self
            .workspace
            .as_ref()
            .map(|w| (w.workspace_id, w.root_path.clone()))
        else {
            self.cmake_project.last_configure_error =
                Some(pinara_core::tr!("workbench.build.cmake_open_project_first").to_string());
            if let Some(err) = &self.cmake_project.last_configure_error {
                self.notices.error(err.clone());
            }
            cx.notify();
            return;
        };

        let frontend = match self.build_frontend() {
            Ok(frontend) => frontend,
            Err(reason) => {
                self.cmake_project.last_configure_error = Some(reason.into());
                if let Some(err) = &self.cmake_project.last_configure_error {
                    self.notices.error(err.clone());
                }
                self.push_log(format!("[CMake] {reason}"));
                cx.notify();
                return;
            }
        };

        let Some(preset) = self.cmake_project.active_configure_preset().cloned() else {
            let msg = pinara_core::tr!("workbench.build.cmake_preset_missing").to_string();
            self.cmake_project.last_configure_error = Some(msg.clone());
            self.notices.error(msg.clone());
            self.push_log(format!("[CMake] {msg}"));
            cx.notify();
            return;
        };

        if let Some(prev) = self.cmake_project.active_configure_cancel.take() {
            prev.cancel();
        }

        self.record_active_workspace_trusted(window, cx);
        self.cmake_project.configure_epoch = self.cmake_project.configure_epoch.saturating_add(1);
        let cfg_epoch = self.cmake_project.configure_epoch;
        let ws_epoch = self.workspace_epoch;
        let task_id = TaskId(self.next_task_id);
        self.next_task_id += 1;

        let cancel = CancelToken::new();
        self.cmake_project.active_configure_cancel = Some(cancel.clone());
        self.cmake_project.configuring = true;
        self.cmake_project.last_configure_error = None;
        self.cmake_project.file_api_error = None;
        self.results_tab = Some(ResultsTab::Output);
        self.status_notice = pinara_core::tr!(
            "workbench.build.cmake_configure_status",
            preset = &preset.name
        );
        self.push_log(pinara_core::tr!(
            "workbench.build.cmake_configure_log_start",
            task_id = task_id.0,
            preset = &preset.name,
            source_dir = source_dir.display()
        ));
        cx.notify();

        let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::channel(128);
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let preset_name_for_log = preset.name.clone();
        let req = CmakeConfigureRequest {
            task_id,
            workspace_id: ws_id,
            workspace_epoch: ws_epoch,
            timeout: frontend.configure_timeout(),
            frontend,
            source_dir,
            preset,
        };

        let handle = self.runtime.handle();
        let build_locks = self.runtime.build_dir_locks();
        handle.spawn(async move {
            let res = configure_preset_and_read_file_api_locked(
                req,
                &build_locks,
                cancel,
                Some(chunk_tx),
            )
            .await;
            let _ = done_tx.send(res);
        });

        let task = cx.spawn_in(window, async move |this, window| {
            while let Some(chunk) = chunk_rx.recv().await {
                let prefix = match chunk.stream {
                    OutputStream::Stdout => "[cmake:out]",
                    OutputStream::Stderr => "[cmake:err]",
                };
                let lines: Vec<String> = chunk
                    .text_lossy
                    .lines()
                    .map(|line| format!("{prefix} {line}"))
                    .collect();
                if lines.is_empty() {
                    continue;
                }
                let ok = this.update_in(window, |this, _window, cx| {
                    if this.workspace_epoch != ws_epoch
                        || this.cmake_project.configure_epoch != cfg_epoch
                    {
                        return;
                    }
                    for line in lines {
                        this.push_log(line);
                    }
                    cx.notify();
                });
                if ok.is_err() {
                    return;
                }
            }

            let Ok(result) = done_rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, _window, cx| {
                if this.workspace_epoch != ws_epoch
                    || this.cmake_project.configure_epoch != cfg_epoch
                {
                    return;
                }
                this.cmake_project.configuring = false;
                this.cmake_project.active_configure_cancel = None;

                match result {
                    Ok(outcome) => {
                        if !outcome.process_result.is_success() {
                            this.cmake_project.file_api = None;
                            let status_desc = match &outcome.process_result.status {
                                ProcessExitStatus::Exited(code) => {
                                    pinara_core::tr!(
                                        "workbench.build.process_exit_code",
                                        code = code
                                    )
                                }
                                ProcessExitStatus::TimedOut => {
                                    pinara_core::tr!("workbench.build.process_timed_out")
                                        .to_string()
                                }
                                ProcessExitStatus::Cancelled => {
                                    pinara_core::tr!("workbench.build.process_cancelled")
                                        .to_string()
                                }
                                ProcessExitStatus::SpawnFailed(e) => {
                                    pinara_core::tr!(
                                        "workbench.build.process_spawn_failed",
                                        err = e
                                    )
                                }
                                ProcessExitStatus::Terminated => {
                                    pinara_core::tr!("workbench.build.process_terminated")
                                        .to_string()
                                }
                            };
                            let stderr_snippet = outcome
                                .process_result
                                .stderr_lossy()
                                .lines()
                                .find(|l| !l.trim().is_empty())
                                .unwrap_or("")
                                .trim()
                                .to_string();
                            let msg = if stderr_snippet.is_empty() {
                                pinara_core::tr!(
                                    "workbench.build.cmake_configure_failed",
                                    preset = preset_name_for_log,
                                    status = status_desc
                                )
                            } else {
                                pinara_core::tr!(
                                    "workbench.build.cmake_configure_failed_detail",
                                    preset = preset_name_for_log,
                                    status = status_desc,
                                    detail = stderr_snippet
                                )
                            };
                            this.cmake_project.last_configure_error = Some(msg.clone());
                            this.report_error(msg.clone());
                            this.push_log(format!("[CMake] {msg}"));
                            this.apply_build_diagnostics(outcome.diagnostics, cx);
                        } else if let Some(snap) = outcome.snapshot {
                            this.apply_build_diagnostics(outcome.diagnostics, cx);
                            let exec_count = snap.executable_targets().len();
                            let resolved_target =
                                this.cmake_project.resolve_target_selection(&snap);
                            this.cmake_project.selected_target = resolved_target.clone();
                            if let Some(t) = &resolved_target {
                                this.cmake_project.project_config.build.target = Some(t.clone());
                            }
                            this.cmake_project.project_config.build.configure_preset =
                                Some(preset_name_for_log.clone());
                            this.cmake_project.recompute_dirty();

                            this.cmake_project.effective_build_dir = Some(snap.build_dir.clone());
                            this.cmake_project.toolchain_verification =
                                outcome.toolchain_verification.clone();
                            let mut verification_failed_error: Option<String> = None;
                            if !this.cmake_project.project_config.build.is_esp_idf() {
                                if let Some(verif) = &outcome.toolchain_verification {
                                    if !verif.is_fully_consistent() {
                                        let discrepancies = verif.discrepancy_messages();
                                        for msg in &discrepancies {
                                            this.push_log(pinara_core::tr!(
                                                "workbench.build.log_cmake_warning",
                                                msg = msg
                                            ));
                                        }
                                        verification_failed_error = Some(pinara_core::tr!(
                                            "engine.cmake.toolchain_lock_unsatisfied_stopped",
                                            details = discrepancies.join("; ")
                                        ));
                                    }
                                } else if let ToolchainConsistencyStatus::Mismatch {
                                    detail, ..
                                } = snap.check_arm_gcc_consistency(
                                    this.ready_tool_path(ToolKind::ArmGcc).as_deref(),
                                ) {
                                    this.push_log(pinara_core::tr!(
                                        "workbench.build.log_cmake_warning",
                                        msg = detail
                                    ));
                                }
                            }

                            this.cmake_project.file_api_error = None;
                            if let Some(err_msg) = verification_failed_error {
                                this.cmake_project.last_configure_error = Some(err_msg.clone());
                                this.report_error(err_msg.clone());
                                this.push_log(pinara_core::tr!(
                                    "workbench.build.log_error",
                                    msg = err_msg
                                ));
                            } else {
                                let target_label = resolved_target
                                    .as_deref()
                                    .unwrap_or_else(|| pinara_core::tr!("workbench.build.none"));
                                let notice = pinara_core::tr!(
                                    "workbench.build.cmake_configure_done",
                                    preset = &preset_name_for_log,
                                    exec_count = exec_count,
                                    target = target_label
                                );
                                this.cmake_project.last_configure_error = None;
                                this.report_success(notice.clone());
                                this.push_log(pinara_core::tr!(
                                    "workbench.build.cmake_configure_done_log",
                                    notice = &notice,
                                    index_file = &snap.index_file,
                                    entry_count = snap.compile_commands.entry_count
                                ));
                            }
                            this.cmake_project.file_api = Some(snap);
                            this.reconcile_lsp_session(false, cx);
                        } else {
                            let err = outcome.file_api_error.unwrap_or_else(|| {
                                pinara_core::tr!("workbench.build.cmake_file_api_parse_failed")
                                    .to_string()
                            });
                            this.cmake_project.file_api = None;
                            this.cmake_project.file_api_error = Some(err.clone());
                            this.report_error(err.clone());
                            this.push_log(pinara_core::tr!(
                                "workbench.build.log_cmake_warning",
                                msg = err
                            ));
                        }
                    }
                    Err(PinaraError::Cancelled(msg)) => {
                        this.report_info(msg.clone());
                        this.push_log(format!("[CMake] {msg}"));
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        this.cmake_project.last_configure_error = Some(msg.clone());
                        this.report_error(msg.clone());
                        this.push_log(pinara_core::tr!("workbench.build.log_error", msg = msg));
                    }
                }
                cx.notify();
                this.drain_deferred_cubemx_regeneration(_window, cx);
            });
        });
        self.cmake_project.configure_task = task;
    }

    pub fn cancel_cmake_configure(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.cmake_project.active_configure_cancel.take() {
            cancel.cancel();
            self.cmake_project.configuring = false;
            self.cmake_project.configure_epoch =
                self.cmake_project.configure_epoch.saturating_add(1);
            let msg = pinara_core::tr!("workbench.build.cmake_configure_cancelled").to_string();
            self.report_info(msg.clone());
            self.push_log(format!("[CMake] {msg}"));
            self.drain_deferred_cubemx_regeneration_headless(cx);
            cx.notify();
        }
    }

    /// Atomically persists `.pinara/project.toml` containing ONLY workflow references
    /// (`configure_preset`, `target`, etc.), never CMake macros/includes/sources.
    pub fn save_project_config(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.save_project_config_headless(cx);
    }

    fn save_project_config_headless(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.workspace.as_ref().map(|w| w.root_path.clone()) else {
            return;
        };
        if self.cmake_project.saving_project_config {
            self.cmake_project.pending_project_config_save = true;
            return;
        }

        let mut cfg = self.cmake_project.project_config.clone();
        if cfg.name.trim().is_empty() {
            cfg.name = root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "pinara-project".to_string());
        }
        if let Some(entry) = self.active_project_entry() {
            cfg.build.set_provider_kind(entry.provider);
            cfg.build.project_file = Some(entry.project_file.to_string_lossy().replace('\\', "/"));
        }
        match cfg.build.provider_kind() {
            Some(BuildProviderKind::KeilUvprojx) => {
                cfg.build.configure_preset = None;
                cfg.build.target = self.cmake_project.selected_keil_target.clone();
            }
            Some(BuildProviderKind::Makefile) => {
                cfg.build.configure_preset = None;
                cfg.build.target = self.cmake_project.selected_makefile_goal.clone();
            }
            Some(BuildProviderKind::Cmake | BuildProviderKind::EspIdf) | None => {
                cfg.build.configure_preset = self.cmake_project.selected_preset.clone();
                cfg.build.target = self.cmake_project.selected_target.clone();
            }
        }

        let ws_epoch = self.workspace_epoch;
        self.cmake_project.saving_project_config = true;
        cx.notify();

        let store = ProjectConfigStore::for_workspace(&root);
        let handle = self.runtime.handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.spawn(async move {
            let res = store.save(&cfg).await;
            let _ = tx.send((cfg, res));
        });

        let io_id = self.alloc_io_task_id();
        let task = cx.spawn(async move |this, cx| {
            let Ok((saved_cfg, result)) = rx.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.io_tasks.remove(&io_id);
                if this.workspace_epoch != ws_epoch {
                    return;
                }
                this.cmake_project.saving_project_config = false;
                match result {
                    Ok(path) => {
                        if !this.cmake_project.pending_project_config_save {
                            this.cmake_project.saved_project_config = saved_cfg.clone();
                            this.cmake_project.project_config = saved_cfg;
                        } else {
                            this.cmake_project.saved_project_config = saved_cfg;
                        }
                        this.cmake_project.project_config_existed = true;
                        this.cmake_project.project_config_error = None;
                        this.cmake_project.recompute_dirty();
                        let notice = pinara_core::tr!(
                            "workbench.build.project_config_saved",
                            path = path.display()
                        );
                        this.report_success(notice.clone());
                        this.push_log(format!("[CMake] {notice}"));
                    }
                    Err(err) => {
                        let msg = pinara_core::tr!(
                            "workbench.build.project_config_save_failed",
                            err = err
                        );
                        this.cmake_project.project_config_error = Some(msg.clone());
                        this.notices.error(msg.clone());
                        this.push_log(pinara_core::tr!("workbench.build.log_error", msg = msg));
                    }
                }
                if std::mem::replace(&mut this.cmake_project.pending_project_config_save, false) {
                    this.save_project_config_headless(cx);
                }
                cx.notify();
            });
        });
        self.io_tasks.insert(io_id, task);
    }

    // -------------------------------------------------------------------------
    // CMake Configure/Build Orchestration, Cancellation & Bounded Logs (M2 / B-02)
    // -------------------------------------------------------------------------

    pub fn set_build_parallel_jobs(&mut self, jobs: usize, cx: &mut Context<Self>) {
        self.build_panel.set_parallel_jobs(jobs);
        let actual = self.build_panel.parallel_jobs;
        self.report_success(pinara_core::tr!(
            "workbench.build.build_parallel_jobs_updated",
            jobs = actual
        ));
        cx.notify();
    }

    pub fn toggle_build_unsaved_policy(&mut self, cx: &mut Context<Self>) {
        self.build_panel.toggle_unsaved_policy();
        self.report_success(pinara_core::tr!(
            "workbench.build.build_unsaved_policy_updated",
            policy = self.build_panel.unsaved_policy.label()
        ));
        cx.notify();
    }

    #[allow(dead_code)]
    pub fn set_build_unsaved_policy(&mut self, policy: UnsavedFilesPolicy, cx: &mut Context<Self>) {
        self.build_panel.unsaved_policy = policy;
        cx.notify();
    }

    pub fn toggle_build_errors_only(&mut self, cx: &mut Context<Self>) {
        self.build_panel.errors_only_filter = !self.build_panel.errors_only_filter;
        cx.notify();
    }

    pub fn toggle_build_auto_scroll(&mut self, cx: &mut Context<Self>) {
        self.build_panel.auto_scroll = !self.build_panel.auto_scroll;
        if self.build_panel.auto_scroll {
            self.build_panel.log_scroll_handle.scroll_to_bottom();
        }
        cx.notify();
    }

    pub fn clear_output(&mut self, cx: &mut Context<Self>) {
        self.output_lines.clear();
        self.build_panel.log_buffer.clear();
        cx.notify();
    }

    pub fn dismiss_build_trust_gate(&mut self, cx: &mut Context<Self>) {
        self.invalidate_pending_trust_requests();
        cx.notify();
    }

    pub fn toggle_build_memory_details(&mut self, cx: &mut Context<Self>) {
        self.build_panel.memory_details_expanded = !self.build_panel.memory_details_expanded;
        cx.notify();
    }

    pub fn set_build_memory_details_tab(
        &mut self,
        tab: crate::panels::build_output::MemoryDetailsTab,
        cx: &mut Context<Self>,
    ) {
        self.build_panel.memory_details_tab = tab;
        cx.notify();
    }

    pub fn active_memory_artifact(&self) -> Option<(&pinara_core::BuildArtifact, bool)> {
        self.build_panel.active_memory_artifact(
            self.cmake_project.selected_preset.as_deref(),
            self.cmake_project.selected_target.as_deref(),
        )
    }

    pub fn active_linker_overflows(&self) -> &[pinara_core::LinkerOverflowReport] {
        self.build_panel.active_linker_overflows(
            self.cmake_project.selected_preset.as_deref(),
            self.cmake_project.selected_target.as_deref(),
        )
    }

    /// Navigates to the source definition of a Top firmware symbol (`A2-02`) without UI-thread I/O.
    pub fn navigate_to_firmware_symbol(
        &mut self,
        symbol: pinara_core::ElfSymbolUsage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(prev_cancel) = self.build_panel.symbol_nav_cancel.take() {
            prev_cancel.cancel();
        }
        self.build_panel.symbol_nav_generation =
            self.build_panel.symbol_nav_generation.saturating_add(1);
        let nav_gen = self.build_panel.symbol_nav_generation;

        if let Some(src) = &symbol.source
            && src.path_exists
            && let Some(line) = src.line
        {
            self.navigate_to_location(
                src.file.clone(),
                true,
                Some(line),
                None,
                ColumnUnit::Char,
                window,
                cx,
            );
            return;
        }

        let ws_epoch = self.workspace_epoch;
        let ws_root = self.workspace_root_path().map(Path::to_path_buf);
        let active_build_dir = self
            .active_memory_artifact()
            .map(|(art, _)| art.build_directory.clone())
            .or_else(|| {
                self.cmake_project
                    .active_configure_preset()
                    .and_then(|p| p.binary_dir.clone())
            });
        let sym_name = symbol.name.clone();
        let sym_kind = symbol.kind;
        let hint_src = symbol.source.clone();
        let cancel = CancelToken::new();
        self.build_panel.symbol_nav_cancel = Some(cancel.clone());
        let cancel_for_timeout = cancel.clone();

        let search_job = self.runtime.handle().spawn_blocking(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            pinara_engine::persistence::locate_firmware_symbol_source_with_kind_sync(
                &sym_name,
                Some(sym_kind),
                hint_src.as_ref(),
                ws_root.as_deref(),
                active_build_dir.as_deref(),
                &cancel,
                Some(deadline),
            )
        });
        let runtime_handle = self.runtime.handle().clone();

        let sym_label = symbol.name;
        cx.spawn_in(window, async move |this, window| {
            let timed = runtime_handle
                .spawn(
                    async move { tokio::time::timeout(Duration::from_secs(5), search_job).await },
                )
                .await
                .ok();
            let found = match timed {
                Some(Ok(Ok(res))) => res,
                _ => {
                    cancel_for_timeout.cancel();
                    None
                }
            };
            let _ = this.update_in(window, |wb, window, cx| {
                if wb.workspace_epoch != ws_epoch || wb.build_panel.symbol_nav_generation != nav_gen
                {
                    return;
                }
                wb.build_panel.symbol_nav_cancel = None;
                if let Some((path, line)) = found {
                    wb.navigate_to_location(
                        path,
                        true,
                        Some(line),
                        None,
                        ColumnUnit::Char,
                        window,
                        cx,
                    );
                } else {
                    wb.report_warning(pinara_core::tr!(
                        "panels.build_output.symbol_source_unavailable",
                        symbol = sym_label
                    ));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // -------------------------------------------------------------------------
    // Compile/Configure/Link Diagnostics & Navigation (M2 / B-04)
    // -------------------------------------------------------------------------

    pub fn set_diagnostic_source_filter(
        &mut self,
        filter: DiagnosticSourceFilter,
        cx: &mut Context<Self>,
    ) {
        self.build_panel.diagnostics.source_filter = filter;
        cx.notify();
    }

    pub fn set_diagnostic_phase_filter(
        &mut self,
        filter: DiagnosticPhaseFilter,
        cx: &mut Context<Self>,
    ) {
        self.build_panel.diagnostics.phase_filter = filter;
        cx.notify();
    }

    pub fn set_diagnostic_severity_filter(
        &mut self,
        filter: DiagnosticSeverityFilter,
        cx: &mut Context<Self>,
    ) {
        self.build_panel.diagnostics.severity_filter = filter;
        cx.notify();
    }

    pub fn apply_build_diagnostics(
        &mut self,
        collection: DiagnosticCollection,
        cx: &mut Context<Self>,
    ) {
        self.build_panel.diagnostics.replace(collection);
        self.sync_all_open_tab_diagnostics(cx);
    }

    fn clear_all_editor_diagnostics(&self, cx: &mut Context<Self>) {
        for tab in self.tabs.values() {
            tab.editor.set_diagnostics(&[], cx);
        }
    }

    fn sync_all_open_tab_diagnostics(&self, cx: &mut Context<Self>) {
        for tab in self.tabs.values() {
            let matching = self
                .build_panel
                .diagnostics
                .collection
                .for_file(&tab.meta.path);
            tab.editor.set_diagnostics(&matching, cx);
        }
    }

    fn apply_diagnostics_to_tab(&self, doc_id: DocumentId, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(&doc_id) {
            let matching = self
                .build_panel
                .diagnostics
                .collection
                .for_file(&tab.meta.path);
            tab.editor.set_diagnostics(&matching, cx);
        }
    }

    fn maybe_consume_pending_navigation(
        &mut self,
        doc_id: DocumentId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(tab) = self.tabs.get(&doc_id) else {
            return false;
        };
        let Some(nav) = self
            .build_panel
            .diagnostics
            .pending_navigation
            .take_if(|nav| {
                nav.workspace_epoch == self.workspace_epoch && nav.target_key == tab.meta.path_key
            })
        else {
            return false;
        };
        let landed = match nav.target {
            JumpTarget::GraphSource(_, _, panel) if !self.graph_navigation_is_current(panel) => {
                self.finish_navigation(false, cx);
                return false;
            }
            JumpTarget::Definition(pos, enc) | JumpTarget::GraphSource(pos, enc, _) => {
                tab.editor.jump_to_lsp_position(pos, enc, window, cx)
            }
            JumpTarget::Bookmark(line) => {
                tab.editor
                    .jump_to_line_column(line, None, bookmark_column_unit(), window, cx)
            }
            JumpTarget::Location(line, column, unit) => tab
                .editor
                .jump_to_line_column(line, column, unit, window, cx),
        };
        let focus_editor = tab.editor.entity().clone();
        window.defer(cx, move |window, cx| {
            focus_editor.update(cx, |state, cx| state.focus(window, cx));
        });
        self.report_info(match nav.target {
            JumpTarget::Bookmark(_) => {
                pinara_core::tr!("workbench.actions.bookmark_jumped", line = landed.line + 1)
            }
            JumpTarget::Definition(..) => pinara_core::tr!(
                "workbench.build.nav_jumped_to_definition",
                path = tab.meta.path.display(),
                line = landed.line + 1,
                col = landed.character + 1
            ),
            JumpTarget::GraphSource(..) => pinara_core::tr!(
                "code_graph.located",
                path = tab.meta.path.display(),
                line = landed.line + 1,
                col = landed.character + 1
            ),
            JumpTarget::Location(..) => pinara_core::tr!(
                "workbench.build.nav_located_diagnostic",
                path = tab.meta.path.display(),
                line = landed.line + 1,
                col = landed.character + 1
            ),
        });
        self.finish_navigation(true, cx);
        true
    }

    pub fn navigate_to_diagnostic(
        &mut self,
        diagnostic_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.build_panel.diagnostics.selected_id = Some(diagnostic_id);
        self.build_panel.diagnostics.has_navigated_current_selection = true;
        let Some(diag) = self
            .build_panel
            .diagnostics
            .find_by_id(diagnostic_id)
            .cloned()
        else {
            cx.notify();
            return;
        };
        let Some(target_path) = diag
            .resolved_path
            .clone()
            .or_else(|| diag.raw_path.as_ref().map(PathBuf::from))
        else {
            if let Some(ov) = &diag.memory_overflow {
                let unknown = pinara_core::tr!("workbench.build.unknown");
                self.report_warning(pinara_core::tr!(
                    "workbench.build.diag_memory_overflow_no_source",
                    region = ov.region.as_deref().unwrap_or(unknown),
                    section = ov.section.as_deref().unwrap_or(unknown)
                ));
            } else {
                self.report_warning(pinara_core::tr!(
                    "workbench.build.diag_no_source_location",
                    message = diag.message
                ));
            }
            cx.notify();
            return;
        };
        self.navigate_to_location(
            target_path,
            diag.path_exists,
            diag.line,
            diag.column,
            diag.column_unit,
            window,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn navigate_to_location(
        &mut self,
        path: PathBuf,
        path_exists: bool,
        line: Option<u32>,
        column: Option<u32>,
        column_unit: ColumnUnit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !path_exists && self.tab_strip.find_by_path(&path).is_none() {
            self.report_warning(pinara_core::tr!(
                "workbench.build.diag_file_missing",
                path = path.display()
            ));
            cx.notify();
            return;
        }

        // Dismiss overlay panels so the target editor is immediately visible.
        self.tools_settings.open = false;
        let target_line = line.unwrap_or(1);
        self.build_panel.diagnostics.pending_navigation = Some(PendingDiagnosticNavigation {
            target_key: FilePathKey::from_path(&path),
            target: JumpTarget::Location(target_line, column, column_unit),
            workspace_epoch: self.workspace_epoch,
        });
        self.open_path(path, window, cx);
    }

    pub fn navigate_next_diagnostic(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(next_id) = self.build_panel.diagnostics.next_navigable_id(forward) else {
            self.report_warning(
                pinara_core::tr!("workbench.build.diag_none_navigable").to_string(),
            );
            cx.notify();
            return;
        };
        self.results_tab = Some(ResultsTab::Problems);
        self.navigate_to_diagnostic(next_id, window, cx);
    }

    fn is_path_in_workspace(&self, path: &Path) -> bool {
        self.workspace
            .as_ref()
            .is_some_and(|ws| ws.contains_path(path))
    }

    fn is_path_in_active_build_dir(&self, path: &Path) -> bool {
        let is_under = |dir: &Path| -> bool {
            let dir_key = FilePathKey::from_path(dir);
            let file_key = FilePathKey::from_path(path);
            let dir_str = dir_key.as_str();
            let file_str = file_key.as_str();
            file_str == dir_str
                || (file_str.starts_with(dir_str)
                    && file_str
                        .as_bytes()
                        .get(dir_str.len())
                        .is_some_and(|&b| b == b'/' || b == b'\\'))
        };

        if let Some(ws_root) = self.workspace_root_path()
            && is_under(&ws_root.join(".pinara"))
        {
            return true;
        }

        match self.active_build_provider() {
            Some(BuildProviderKind::KeilUvprojx) => {
                let (Some(ws_root), Some(proj), Some(target)) = (
                    self.workspace_root_path(),
                    self.cmake_project.keil_project.as_ref(),
                    self.cmake_project.active_keil_target(),
                ) else {
                    return false;
                };
                let uvprojx_dir = ws_root
                    .join(&proj.project_file)
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| ws_root.to_path_buf());
                let out_dir = target.resolve_output_dir_abs_path(&uvprojx_dir);
                if is_under(&out_dir) {
                    return true;
                }
                if let Some(list_rel) = target.listing_dir_from_uvprojx.as_ref()
                    && is_under(&uvprojx_dir.join(list_rel))
                {
                    return true;
                }
                false
            }
            Some(BuildProviderKind::Makefile) => {
                let (Some(ws_root), Some(proj)) = (
                    self.workspace_root_path(),
                    self.cmake_project.makefile_project.as_ref(),
                ) else {
                    return false;
                };
                let make_dir = ws_root
                    .join(&proj.project_file)
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| ws_root.to_path_buf());
                is_under(&proj.resolve_build_dir_abs(&make_dir))
            }
            _ => {
                if let Some(snap) = &self.cmake_project.file_api
                    && is_under(&snap.build_dir)
                {
                    return true;
                }
                if let Some(eff_dir) = &self.cmake_project.effective_build_dir
                    && is_under(eff_dir)
                {
                    return true;
                }
                if let Some(p) = self.cmake_project.active_configure_preset()
                    && p.binary_dir.as_ref().is_some_and(|d| is_under(d))
                {
                    return true;
                }
                false
            }
        }
    }

    pub(crate) fn current_workspace_input_version(&self) -> u64 {
        self.workspace_input_version
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn bump_workspace_input_version(&self) -> u64 {
        self.workspace_input_version
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1
    }

    fn mark_document_changed(&mut self, path: &Path) {
        if self.is_path_in_workspace(path) && !self.is_path_in_active_build_dir(path) {
            self.bump_workspace_input_version();
            if self.build_panel.running {
                self.build_panel.source_modified_during_build = true;
            }
            if pinara_engine::watcher::is_firmware_source(path) {
                self.debug_panel
                    .record_source_change(path, current_unix_ms());
            }
        }
    }

    /// Explicitly trusts the current workspace and runs the requested configure/build action.
    pub fn trust_and_run_build(
        &mut self,
        action: BuildActionKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.record_active_workspace_trusted(window, cx);
        self.build_panel.trust_gate_pending_action = None;
        if let Some(request) = self.workflow_state.pending_trust_request.take() {
            let live_ws_id = self.workspace.as_ref().map(|w| w.workspace_id);
            let live_target = self.active_workflow_target_key();
            if action == BuildActionKind::Build {
                if request.matches_live_context(live_ws_id, self.workspace_epoch, &live_target) {
                    self.trigger_workflow_intent(request.intent, window, cx);
                }
                return;
            }
        }
        self.trigger_build(action, window, cx);
    }

    /// Entry point for M2 / B-02 configure/build actions:
    /// 1. Enforces workspace trust gate (never runs untrusted CMake scripts silently);
    /// 2. Verifies CMake executable & active preset;
    /// 3. Applies `UnsavedFilesPolicy` (by default atomically saves modified workspace tabs first,
    ///    aborting cleanly if any save fails due to mixed EOL, lossy encoding, or external conflict);
    /// 4. Dispatches `run_cmake_build_pipeline` with per-build-directory mutex, separated critical
    ///    state channel, and 20 Hz batched bounded log channel.
    pub fn trigger_build(
        &mut self,
        action: BuildActionKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.results_tab = Some(ResultsTab::Output);

        if self.workspace.is_none() {
            let msg = pinara_core::tr!("workbench.build.build_open_project_first").to_string();
            self.build_panel.log_buffer.push_system(
                BuildStage::Preflight,
                pinara_core::tr!("workbench.build.log_error", msg = &msg),
                current_unix_ms(),
            );
            self.report_error(msg);
            cx.notify();
            return;
        }

        if self.is_workflow_running()
            || self.build_panel.running
            || self.build_panel.pending_build_after_save.is_some()
        {
            let msg = pinara_core::tr!("workbench.build.build_already_running").to_string();
            self.build_panel.log_buffer.push_system(
                BuildStage::Preflight,
                pinara_core::tr!("workbench.build.log_mutex", msg = &msg),
                current_unix_ms(),
            );
            self.report_warning(msg);
            cx.notify();
            return;
        }

        if !self.cmake_project.trust_state.is_trusted() {
            self.build_panel.trust_gate_pending_action = Some(action);
            let msg = pinara_core::tr!(
                "workbench.build.build_untrusted_blocked",
                action = action.label()
            );
            self.build_panel.log_buffer.push_system(
                BuildStage::Preflight,
                pinara_core::tr!("workbench.build.log_trust_gate", msg = &msg),
                current_unix_ms(),
            );
            self.status_notice = msg;
            cx.notify();
            return;
        }

        if let Err(msg) = self.active_provider_build_preflight() {
            self.build_panel.log_buffer.push_system(
                BuildStage::Preflight,
                pinara_core::tr!("workbench.build.log_error", msg = &msg),
                current_unix_ms(),
            );
            self.report_error(msg);
            cx.notify();
            return;
        }

        self.build_panel.trust_gate_pending_action = None;

        // Handle unsaved documents in the active workspace before invoking CMake
        if self.build_panel.unsaved_policy == UnsavedFilesPolicy::SaveWorkspaceModified {
            self.save_workspace_then_build(action, window, cx);
        } else {
            self.execute_build_pipeline(action, window, cx);
        }
    }

    fn save_workspace_then_build(
        &mut self,
        action: BuildActionKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let required: Vec<_> = self
            .tabs
            .iter()
            .filter_map(|(&id, tab)| {
                (!tab.meta.is_untitled
                    && self.is_path_in_workspace(&tab.meta.path)
                    && (tab.meta.is_dirty()
                        || tab.is_saving
                        || tab.editor.is_composing(cx)
                        || self.format_tasks.contains_key(&id)))
                .then_some(id)
            })
            .collect();
        if required.is_empty() {
            self.execute_build_pipeline(action, window, cx);
            return;
        }

        self.build_panel.pending_save_doc_ids = required.iter().copied().collect();
        self.build_panel.pending_build_after_save = Some(action);
        self.build_panel.current_stage = BuildStage::SavingUnsaved;
        self.build_panel.current_action = Some(action);
        let msg = pinara_core::tr!(
            "workbench.build.build_waiting_unsaved",
            count = required.len()
        );
        self.build_panel.log_buffer.push_system(
            BuildStage::SavingUnsaved,
            msg.clone(),
            current_unix_ms(),
        );
        self.status_notice = msg;
        cx.notify();
        for id in required {
            if self.format_tasks.contains_key(&id) && !self.tabs[&id].editor.is_composing(cx) {
                continue;
            }
            if matches!(
                self.save_document_with_options(id, false, false, window, cx),
                SaveStart::Blocked | SaveStart::Prompted
            ) {
                self.on_document_save_settled_for_build(id, true, window, cx);
                return;
            }
        }
    }

    fn on_document_save_settled_for_build(
        &mut self,
        doc_id: DocumentId,
        save_failed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.build_panel.pending_save_doc_ids.remove(&doc_id) {
            return;
        }
        if save_failed {
            let action = self
                .build_panel
                .pending_build_after_save
                .take()
                .unwrap_or(BuildActionKind::Build);
            self.build_panel.pending_save_doc_ids.clear();
            self.build_panel.current_stage = BuildStage::Idle;
            self.build_panel.current_action = None;

            let path = self
                .tabs
                .get(&doc_id)
                .map(|tab| tab.meta.path.display().to_string())
                .unwrap_or_else(|| {
                    pinara_core::tr!("workbench.build.doc_id_fallback", id = doc_id.0)
                });
            let headline = pinara_core::tr!(
                "workbench.build.build_aborted_save_failed",
                path = &path,
                reason = &self.status_notice
            );
            let now = current_unix_ms();
            self.build_panel.log_buffer.push_system(
                BuildStage::SavingUnsaved,
                pinara_core::tr!("workbench.build.log_error", msg = &headline),
                now,
            );
            let (preset_name, target_label_for_fail, build_dir) = self.active_build_banner_labels();
            let ws_id = self
                .workspace
                .as_ref()
                .map(|w| w.workspace_id)
                .unwrap_or(WorkspaceId(0));
            let task_id = TaskId(self.next_task_id);
            self.next_task_id += 1;
            self.build_panel.linker_overflows.clear();
            self.build_panel.last_run = Some(BuildRunSummary {
                task_id,
                workspace_id: ws_id,
                workspace_epoch: self.workspace_epoch,
                action,
                target_identity: self.active_build_target_identity(),
                preset_name,
                target_name: Some(target_label_for_fail).filter(|s| !s.is_empty()),
                build_dir,
                parallel_jobs: self.build_panel.parallel_jobs,
                configured_this_run: false,
                status: BuildStatus::Failed {
                    kind: BuildFailureKind::UnsavedSaveFailed,
                    headline: headline.clone(),
                },
                started_at_ms: now,
                finished_at_ms: now,
                duration_ms: 0,
                command_line_display: String::new(),
                exit_code: None,
                verified_elf: None,
                artifact: None,
                source_modified_during_build: false,
                stdout_truncated: false,
                stderr_truncated: false,
                job_cleanup_error: None,
            });
            self.report_error(headline.clone());
            self.on_workflow_save_failed(headline, cx);
            cx.notify();
            return;
        }

        if self.build_panel.pending_save_doc_ids.is_empty() {
            if self.is_workflow_running() {
                self.build_panel.pending_build_after_save = None;
                let _ = self.on_workflow_saves_settled(window, cx);
            } else if let Some(action) = self.build_panel.pending_build_after_save.take() {
                // Edits can arrive in any tab while another tab's write is in flight.
                self.save_workspace_then_build(action, window, cx);
            }
        }
    }

    fn execute_build_pipeline(
        &mut self,
        action: BuildActionKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.execute_build_pipeline_for_workflow(action, None, window, cx);
    }

    pub(in crate::app) fn execute_build_pipeline_for_workflow(
        &mut self,
        action: BuildActionKind,
        workflow_run_id: Option<WorkflowRunId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((ws_id, source_dir)) = self
            .workspace
            .as_ref()
            .map(|w| (w.workspace_id, w.root_path.clone()))
        else {
            return;
        };
        if self.active_provider_build_preflight().is_err() {
            return;
        }

        let (banner_preset, banner_target, active_build_dir) = self.active_build_banner_labels();

        self.build_panel.build_epoch = self.build_panel.build_epoch.saturating_add(1);
        self.build_panel.log_buffer.begin_build();
        let build_epoch = self.build_panel.build_epoch;
        let ws_epoch = self.workspace_epoch;
        let task_id = TaskId(self.next_task_id);
        self.next_task_id += 1;

        let cancel = CancelToken::new();
        self.build_panel.active_cancel = Some(cancel.clone());
        self.success_notice = None;
        self.build_panel.running = true;
        self.build_panel.started_at_ms = current_unix_ms();
        let initial_input_version = self.current_workspace_input_version();
        self.build_panel.current_stage = BuildStage::Preflight;
        self.build_panel.current_action = Some(action);
        self.build_panel.current_task_id = Some(task_id);
        self.build_panel.source_modified_during_build = false;
        self.build_panel.linker_overflows.clear();
        self.results_tab = Some(ResultsTab::Output);
        if let Some(watcher) = &self.file_watcher {
            watcher.set_active_build_dir(Some(active_build_dir));
            watcher.set_build_in_progress(true);
        }

        self.build_panel.log_buffer.push_system(
            BuildStage::Preflight,
            pinara_core::tr!(
                "workbench.build.build_banner_line",
                action = action.label(),
                preset = &banner_preset,
                target = &banner_target
            ),
            current_unix_ms(),
        );
        if self.build_panel.auto_scroll {
            self.build_panel.log_scroll_handle.scroll_to_bottom();
        }
        self.status_notice = pinara_core::tr!(
            "workbench.build.build_running_status",
            action = action.label(),
            preset = &banner_preset
        );
        cx.notify();

        // Critical events channel (unbounded/reliable, separated from bounded high-frequency logs)
        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
        // Bounded 20 Hz batched log channel so log bursts never block pipes or drop critical events
        let (log_tx, mut log_rx) = tokio::sync::mpsc::channel(64);

        if !self.spawn_active_provider_build_job(
            task_id, ws_id, ws_epoch, action, source_dir, cancel, event_tx, log_tx,
        ) {
            self.build_panel.running = false;
            self.build_panel.active_cancel = None;
            self.build_panel.current_task_id = None;
            if let Some(watcher) = &self.file_watcher {
                watcher.set_build_in_progress(false);
            }
            cx.notify();
            return;
        }

        // Task A: drain 20 Hz log batches into BoundedLogBuffer
        let log_task = cx.spawn_in(window, async move |this, window| {
            while let Some(batch) = log_rx.recv().await {
                let ok = this.update_in(window, |this, _window, cx| {
                    if this.workspace_epoch != ws_epoch
                        || this.build_panel.build_epoch != build_epoch
                    {
                        return;
                    }
                    if batch.dropped_chunks > 0 {
                        this.build_panel
                            .log_buffer
                            .reconcile_channel_dropped(batch.dropped_chunks);
                    }
                    for chunk in batch.chunks {
                        if chunk.stream == BuildLogStream::System {
                            this.build_panel.log_buffer.push_system(
                                chunk.stage,
                                chunk.text_lossy,
                                chunk.timestamp_ms,
                            );
                        } else {
                            this.build_panel.log_buffer.push_chunk(
                                chunk.stage,
                                chunk.stream,
                                &chunk.text_lossy,
                                chunk.timestamp_ms,
                            );
                        }
                    }
                    if this.build_panel.auto_scroll {
                        this.build_panel.log_scroll_handle.scroll_to_bottom();
                    }
                    cx.notify();
                });
                if ok.is_err() {
                    return;
                }
            }
        });
        self.build_panel.log_drain_task = log_task;

        // Task B: handle critical build lifecycle events (never lost under log congestion)
        let event_task = cx.spawn_in(window, async move |this, window| {
            while let Some(event) = event_rx.recv().await {
                let ok = this.update_in(window, |this, window, cx| {
                    if this.workspace_epoch != ws_epoch
                        || this.build_panel.build_epoch != build_epoch
                    {
                        return;
                    }
                    match event {
                        BuildEvent::PhaseChanged(stage) => {
                            this.build_panel.current_stage = stage;
                            this.status_notice = pinara_core::tr!(
                                "workbench.build.build_stage_status",
                                stage = stage.label()
                            );
                        }
                        BuildEvent::FileApiUpdated(snap) => {
                            let snap = *snap;
                            let configured_target = this.cmake_project.selected_target.clone();
                            let resolved_target =
                                this.cmake_project.resolve_target_selection(&snap);
                            this.cmake_project.selected_target = resolved_target.clone();
                            this.on_workflow_build_target_auto_resolved(
                                configured_target.is_none(),
                                resolved_target.as_deref(),
                            );
                            if let Some(t) = resolved_target {
                                this.cmake_project.project_config.build.target = Some(t);
                                this.cmake_project.recompute_dirty();
                            }
                            this.cmake_project.effective_build_dir = Some(snap.build_dir.clone());
                            this.cmake_project.file_api = Some(snap);
                            this.cmake_project.file_api_error = None;
                            this.reconcile_lsp_session(false, cx);
                        }
                        BuildEvent::Finished(mut outcome) => {
                            this.build_panel
                                .log_buffer
                                .flush_pending(this.build_panel.current_stage, current_unix_ms());
                            if outcome.dropped_log_chunks > 0 {
                                this.build_panel
                                    .log_buffer
                                    .reconcile_channel_dropped(outcome.dropped_log_chunks);
                            }

                            outcome.summary.source_modified_during_build |= this
                                .build_panel
                                .source_modified_during_build
                                || initial_input_version != this.current_workspace_input_version();
                            if let Some(artifact) = outcome.summary.artifact.as_mut()
                                && outcome.summary.source_modified_during_build
                            {
                                // Record was written before the UI knew; persist the flag off-thread.
                                artifact.source_state.modified_during_build = true;
                                let store = this.artifact_store.clone();
                                let record = artifact.clone();
                                this.runtime.handle().spawn_blocking(move || {
                                    if let Err(err) = store.save_record_sync(&record) {
                                        tracing::warn!("update artifact record failed: {err}");
                                    }
                                });
                            }

                            this.build_panel.running = false;
                            this.build_panel.active_cancel = None;
                            this.build_panel.current_task_id = None;
                            this.build_panel.current_stage = BuildStage::Completed;
                            if let Some(watcher) = &this.file_watcher {
                                watcher.set_build_in_progress(false);
                            }

                            if let Some(verif) = outcome.toolchain_verification {
                                this.cmake_project.toolchain_verification = Some(verif);
                            }
                            if let Some(snap) = outcome.file_api {
                                this.cmake_project.effective_build_dir =
                                    Some(snap.build_dir.clone());
                                this.cmake_project.file_api = Some(snap);
                                this.cmake_project.file_api_error = None;
                                this.reconcile_lsp_session(false, cx);
                            }

                            let summary = outcome.summary;
                            match &summary.status {
                                BuildStatus::Succeeded | BuildStatus::SucceededWithWarnings => {
                                    // Preserve as latest successful build record (never overwritten by future failures)
                                    if summary.action.runs_build_step() {
                                        this.build_panel.last_successful_build =
                                            Some(summary.clone());
                                        this.build_panel.artifact_pin = summary
                                            .artifact
                                            .as_ref()
                                            .map(|a| this.artifact_store.pin_artifact(a));
                                    }
                                    let mut msg = Self::build_success_message(&summary);
                                    if summary.artifact.is_some()
                                        && this.debug_panel.has_active_session()
                                    {
                                        msg.push_str(pinara_core::tr!(
                                            "workbench.build.build_succeeded_debug_snapshot_suffix"
                                        ));
                                    }
                                    this.status_notice = msg.clone();
                                    this.push_log(pinara_core::tr!(
                                        "workbench.build.log_build",
                                        msg = msg
                                    ));
                                }
                                BuildStatus::Failed { kind, headline } => {
                                    let msg = format!("[{}] {headline}", kind.label());
                                    this.status_notice = msg.clone();
                                    this.push_log(pinara_core::tr!(
                                        "workbench.build.log_build_failed",
                                        msg = msg
                                    ));
                                }
                                BuildStatus::Cancelled { stage } => {
                                    let msg = pinara_core::tr!(
                                        "workbench.build.build_cancelled_stage",
                                        stage = stage.label()
                                    );
                                    this.status_notice = msg.clone();
                                    this.push_log(pinara_core::tr!(
                                        "workbench.build.log_build",
                                        msg = msg
                                    ));
                                }
                                BuildStatus::TimedOut { stage } => {
                                    let msg = pinara_core::tr!(
                                        "workbench.build.build_timed_out_stage",
                                        stage = stage.label()
                                    );
                                    this.status_notice = msg.clone();
                                    this.push_log(pinara_core::tr!(
                                        "workbench.build.log_build_timeout",
                                        msg = msg
                                    ));
                                }
                                _ => {}
                            }

                            let finished_task_id = summary.task_id;
                            this.build_panel.linker_overflows = outcome.linker_overflows;
                            this.apply_build_diagnostics(outcome.diagnostics, cx);
                            this.record_build_result(summary, cx);
                            if this.build_panel.auto_scroll {
                                this.build_panel.log_scroll_handle.scroll_to_bottom();
                            }
                            this.on_workflow_build_finished(
                                workflow_run_id,
                                finished_task_id,
                                window,
                                cx,
                            );
                            this.drain_deferred_cubemx_regeneration(window, cx);
                        }
                    }
                    cx.notify();
                });
                if ok.is_err() {
                    return;
                }
            }
        });
        self.build_panel.build_task = event_task;
    }

    fn build_success_message(summary: &BuildRunSummary) -> String {
        let target = summary
            .target_name
            .as_deref()
            .unwrap_or_else(|| pinara_core::tr!("workbench.build.default_short"));
        if matches!(summary.status, BuildStatus::SucceededWithWarnings) {
            pinara_core::tr!(
                "workbench.build.build_succeeded_with_warnings",
                action = summary.action.label(),
                preset = &summary.preset_name,
                target = target,
                duration_ms = summary.duration_ms
            )
        } else {
            pinara_core::tr!(
                "workbench.build.build_succeeded",
                action = summary.action.label(),
                preset = &summary.preset_name,
                target = target,
                duration_ms = summary.duration_ms
            )
        }
    }

    fn record_build_result(&mut self, summary: BuildRunSummary, cx: &mut Context<Self>) {
        self.notices
            .clear_action(notices::NoticeAction::Diagnostics);
        self.notices
            .clear_action(notices::NoticeAction::BuildOutput);
        if let Some((tone, message)) =
            crate::panels::build_output::build_notice(&self.build_panel, &summary)
        {
            let collection = &self.build_panel.diagnostics.collection;
            let (message, action) = if collection.has_unrecognized_failure_output {
                (
                    format!(
                        "{}\n{}",
                        message,
                        pinara_core::tr!("panels.diagnostics.unrecognized_banner")
                    ),
                    Some(notices::NoticeAction::BuildOutput),
                )
            } else {
                (
                    message,
                    (!collection.is_empty()).then_some(notices::NoticeAction::Diagnostics),
                )
            };
            self.notices.push(tone, message, action);
        } else if crate::panels::build_output::is_plain_success(&summary) {
            self.show_success_notice(Self::build_success_message(&summary), cx);
        }
        self.build_panel.last_run = Some(summary);
    }

    fn show_success_notice(&mut self, message: String, cx: &mut Context<Self>) {
        if !self.settings_ui.config.show_build_flash_success {
            return;
        }
        // Replacing the notice drops the old task and cancels its timer.
        let delay = cx.background_executor().timer(Duration::from_secs(2));
        let dismiss = cx.spawn(async move |this, cx| {
            delay.await;
            let _ = this.update(cx, |wb, cx| {
                wb.success_notice = None;
                cx.notify();
            });
        });
        self.success_notice = Some((message, dismiss));
        cx.notify();
    }

    #[inline(never)]
    fn render_success_notice(&self, cx: &App) -> Option<AnyElement> {
        let (message, _) = self.success_notice.as_ref()?;
        Some(
            div()
                .id("build-flash-success")
                .test_support()
                .role(gpui_kit::Role::Status)
                .aria_label(message.clone())
                .child(ui::banner(
                    BannerTone::Success,
                    PinaraIcon::Check,
                    message.clone(),
                    Empty,
                    cx,
                ))
                .into_any_element(),
        )
    }

    pub fn cancel_build(&mut self, cx: &mut Context<Self>) {
        self.cancel_build_with_reason(
            pinara_core::tr!("workbench.build.build_cancelled_by_user").to_string(),
            cx,
        );
    }

    fn cancel_build_with_reason(&mut self, reason: String, cx: &mut Context<Self>) {
        let had_active =
            self.build_panel.running || self.build_panel.pending_build_after_save.is_some();
        if !had_active {
            return;
        }
        let stage = self.build_panel.current_stage;
        let action = self
            .build_panel
            .current_action
            .unwrap_or(BuildActionKind::Build);
        let task_id = self.build_panel.current_task_id.unwrap_or(TaskId(0));
        let (preset_name, cancel_target_label, build_dir) = self.active_build_banner_labels();
        let target_name = Some(cancel_target_label).filter(|s| !s.is_empty());
        let cancel_identity = self.active_build_target_identity();
        let ws_id = self
            .workspace
            .as_ref()
            .map(|w| w.workspace_id)
            .unwrap_or(WorkspaceId(0));

        // Trigger immediate UI response and Windows Job Object process tree termination
        self.build_panel.cancel_active();
        if let Some(watcher) = &self.file_watcher {
            watcher.set_build_in_progress(false);
        }
        let now = current_unix_ms();
        self.build_panel.log_buffer.flush_pending(stage, now);
        self.build_panel.log_buffer.push_system(
            stage,
            pinara_core::tr!("workbench.build.log_cancel", reason = &reason),
            now,
        );
        self.build_panel.linker_overflows.clear();
        self.build_panel.last_run = Some(BuildRunSummary {
            task_id,
            workspace_id: ws_id,
            workspace_epoch: self.workspace_epoch,
            action,
            target_identity: cancel_identity,
            preset_name,
            target_name,
            build_dir,
            parallel_jobs: self.build_panel.parallel_jobs,
            configured_this_run: false,
            status: BuildStatus::Cancelled { stage },
            started_at_ms: now,
            finished_at_ms: now,
            duration_ms: 0,
            command_line_display: String::new(),
            exit_code: None,
            verified_elf: None,
            artifact: None,
            source_modified_during_build: self.build_panel.source_modified_during_build,
            stdout_truncated: false,
            stderr_truncated: false,
            job_cleanup_error: None,
        });
        self.report_info(reason.clone());
        self.push_log(pinara_core::tr!("workbench.build.log_build", msg = reason));
        if self.build_panel.auto_scroll {
            self.build_panel.log_scroll_handle.scroll_to_bottom();
        }
        if self.is_workflow_running() {
            self.on_workflow_build_cancelled_from_panel(cx);
        }
        self.drain_deferred_cubemx_regeneration_headless(cx);
        cx.notify();
    }

    fn toggle_gutter_preview(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        tab.gutter_preview_enabled = !tab.gutter_preview_enabled;
        let msg = if tab.gutter_preview_enabled {
            let row = tab.editor.cursor_position(cx).line as usize;
            tab.editor.set_highlight_rows(vec![row], cx);
            pinara_core::tr!("workbench.build.gutter_preview_enabled", line = row + 1)
        } else {
            tab.editor.set_highlight_rows(vec![], cx);
            pinara_core::tr!("workbench.build.gutter_preview_disabled").to_string()
        };
        self.report_info(msg);
        cx.notify();
    }

    pub fn start_process_request(
        &mut self,
        label: String,
        request: ProcessRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(prev_cancel) = self.active_cancel.take() {
            prev_cancel.cancel();
        }

        let task_id = request.task_id;
        let cancel = CancelToken::new();
        self.active_cancel = Some(cancel.clone());
        self.results_tab = Some(ResultsTab::Output);
        self.process_state = ProcessUiState::Running {
            task_id,
            label: label.clone(),
        };
        let args_display = request
            .args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        self.push_log(pinara_core::tr!(
            "workbench.build.process_log_started",
            task_id = task_id.0,
            label = &label,
            exe = request.executable.to_string_lossy(),
            args = &args_display
        ));
        cx.notify();

        let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::channel(64);
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<ProcessResult>();
        let handle = self.runtime.handle();

        handle.spawn(async move {
            let runner = ProcessRunner::new();
            let result = runner.run(request, cancel, Some(chunk_tx)).await;
            let _ = done_tx.send(result);
        });

        self._proc_task = cx.spawn_in(window, async move |this, window| {
            while let Some(chunk) = chunk_rx.recv().await {
                let prefix = match chunk.stream {
                    OutputStream::Stdout => "stdout",
                    OutputStream::Stderr => "stderr",
                };
                let text = chunk.text_lossy;
                let updated = this.update_in(window, |this, _window, cx| {
                    for line in text.lines() {
                        if !line.trim().is_empty() {
                            this.push_log(format!("[#{0} {prefix}] {line}", chunk.task_id.0));
                        }
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    return;
                }
            }

            if let Ok(result) = done_rx.await {
                let _ = this.update_in(window, |this, _window, cx| {
                    let is_current = matches!(
                        this.process_state,
                        ProcessUiState::Running { task_id: cur, .. } if cur == result.task_id
                    );
                    let status_text = match &result.status {
                        ProcessExitStatus::Exited(code) => pinara_core::tr!(
                            "workbench.build.process_status_exited",
                            code = code,
                            duration_ms = result.duration_ms
                        ),
                        ProcessExitStatus::Cancelled => pinara_core::tr!(
                            "workbench.build.process_status_cancelled",
                            duration_ms = result.duration_ms
                        ),
                        ProcessExitStatus::TimedOut => pinara_core::tr!(
                            "workbench.build.process_status_timed_out",
                            duration_ms = result.duration_ms
                        ),
                        ProcessExitStatus::SpawnFailed(msg) => pinara_core::tr!(
                            "workbench.build.process_status_spawn_failed",
                            msg = msg
                        ),
                        ProcessExitStatus::Terminated => {
                            pinara_core::tr!("workbench.build.process_status_terminated")
                                .to_string()
                        }
                    };
                    this.push_log(pinara_core::tr!(
                        "workbench.build.process_log_finished",
                        task_id = result.task_id.0,
                        status = &status_text
                    ));
                    if let Some(cleanup_err) = &result.job_cleanup_error {
                        this.push_log(pinara_core::tr!(
                            "workbench.build.process_log_cleanup_warning",
                            err = cleanup_err
                        ));
                    }
                    if is_current {
                        this.active_cancel = None;
                        this.process_state = ProcessUiState::Finished {
                            summary: status_text,
                        };
                    }
                    cx.notify();
                });
            }
        });
    }

    // Action handlers
    pub(crate) fn on_open_folder(
        &mut self,
        _: &OpenFolder,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(pinara_core::tr!("workbench.build.prompt_open_folder").into()),
        });
        let view = cx.entity();
        cx.spawn_in(window, async move |_, window| {
            let path = prompt.await.ok()?.ok()??.into_iter().next()?;
            let _ = window.update(|window, cx| {
                view.update(cx, |this, cx| this.open_folder(path, window, cx));
            });
            Some(())
        })
        .detach();
    }

    fn on_new_untitled_file(
        &mut self,
        _: &NewUntitledFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.new_untitled_tab(window, cx);
    }

    fn on_open_file(&mut self, _: &OpenFile, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(pinara_core::tr!("workbench.build.prompt_open_file").into()),
        });
        let view = cx.entity();
        cx.spawn_in(window, async move |_, window| {
            let paths = prompt.await.ok()?.ok()??;
            let _ = window.update(|window, cx| {
                view.update(cx, |this, cx| {
                    for path in paths {
                        this.open_path(path, window, cx);
                    }
                });
            });
            Some(())
        })
        .detach();
    }

    fn on_save_file(&mut self, _: &SaveFile, window: &mut Window, cx: &mut Context<Self>) {
        self.save_current(window, cx);
    }

    fn on_save_as(&mut self, _: &SaveAs, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active_id) = self.tab_strip.active_id() else {
            self.report_warning(
                pinara_core::tr!("workbench.build.no_open_doc_save_as").to_string(),
            );
            cx.notify();
            return;
        };
        self.prompt_save_as_for_tab(active_id, None, false, window, cx);
    }

    fn on_save_all_files(&mut self, _: &SaveAllFiles, window: &mut Window, cx: &mut Context<Self>) {
        self.save_all(window, cx);
    }

    fn on_reload_file(&mut self, _: &ReloadFile, window: &mut Window, cx: &mut Context<Self>) {
        self.reopen_last_or_reload(window, cx);
    }

    fn on_close_active_tab(
        &mut self,
        _: &CloseActiveTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_document(window, cx);
    }

    fn on_next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        panes::PaneCommand::NextTab.run(self, window, cx);
    }

    fn on_prev_tab(&mut self, _: &PrevTab, window: &mut Window, cx: &mut Context<Self>) {
        panes::PaneCommand::PreviousTab.run(self, window, cx);
    }

    fn on_toggle_sidebar(
        &mut self,
        _: &ToggleSidebar,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sidebar_visible = !self.sidebar_visible;
        cx.notify();
    }

    pub(crate) fn on_toggle_bottom_panel(
        &mut self,
        _: &ToggleBottomPanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_terminal_panel(window, cx);
    }

    fn on_refresh_workspace(
        &mut self,
        _: &RefreshWorkspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refresh_workspace(window, cx);
    }

    fn on_open_tool_settings(
        &mut self,
        _: &OpenToolSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_tool_settings(window, cx);
    }

    pub(crate) fn on_open_cmake_project(
        &mut self,
        _: &OpenCmakeProject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_cmake_project_panel(window, cx);
    }

    fn on_build_project(&mut self, _: &BuildProject, window: &mut Window, cx: &mut Context<Self>) {
        self.trigger_build(BuildActionKind::Build, window, cx);
    }

    fn on_configure_and_build_project(
        &mut self,
        _: &ConfigureAndBuildProject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.trigger_build(BuildActionKind::ConfigureAndBuild, window, cx);
    }

    fn on_rebuild_project(
        &mut self,
        _: &RebuildProject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.trigger_build(BuildActionKind::RebuildCleanFirst, window, cx);
    }

    fn on_cancel_build(&mut self, _: &CancelBuild, _window: &mut Window, cx: &mut Context<Self>) {
        if self.is_workflow_running() {
            self.cancel_workflow_intent(cx);
        } else {
            self.cancel_build(cx);
        }
    }

    fn on_flash_and_run_project(
        &mut self,
        _: &FlashAndRunProject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.trigger_workflow_intent(WorkflowIntent::FlashAndRun, window, cx);
    }

    fn on_debug_project(&mut self, _: &DebugProject, window: &mut Window, cx: &mut Context<Self>) {
        self.trigger_workflow_intent(WorkflowIntent::DebugMain, window, cx);
    }

    fn on_open_cubemx_ioc(
        &mut self,
        _: &OpenCubeMxIoc,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_ioc_in_cubemx(None, window, cx);
    }

    fn on_open_problems_panel(
        &mut self,
        _: &OpenProblemsPanel,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.results_tab = Some(ResultsTab::Problems);
        cx.notify();
    }

    fn on_next_diagnostic(
        &mut self,
        _: &NextDiagnostic,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate_next_diagnostic(true, window, cx);
    }

    fn on_prev_diagnostic(
        &mut self,
        _: &PrevDiagnostic,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate_next_diagnostic(false, window, cx);
    }

    fn on_trigger_lsp_completion(
        &mut self,
        _: &TriggerLspCompletion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.trigger_active_completion(window, cx);
    }

    fn on_trigger_lsp_hover(
        &mut self,
        _: &TriggerLspHover,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.trigger_active_hover(window, cx);
    }

    fn on_trigger_lsp_definition(
        &mut self,
        _: &TriggerLspDefinition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.trigger_active_definition(window, cx);
    }

    pub(crate) fn on_open_lsp_panel(
        &mut self,
        _: &OpenLspPanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.settings_ui.config.lsp_module_enabled {
            return;
        }
        if !self.settings_ui.config.show_status_bar {
            self.open_settings_modal(Some(SettingsPage::LanguageServices), window, cx);
            return;
        }
        self.lsp_state.status_open = true;
        if self.ready_tool_path(ToolKind::Clangd).is_none() {
            self.ensure_package_managers_detected(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn on_restart_lsp_server(
        &mut self,
        _: &RestartLspServer,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.restart_lsp_server(cx);
    }

    pub fn trigger_active_completion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_tab() {
            tab.editor.trigger_completions(window, cx);
        }
    }

    pub fn trigger_active_hover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_tab() {
            tab.editor.trigger_hover(window, cx);
        }
    }

    pub fn trigger_active_definition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_tab() {
            tab.editor.trigger_go_to_definition(window, cx);
        }
    }

    /// Navigates to an LSP `textDocument/definition` target (same-file or cross-file),
    /// loading unopened files asynchronously on the background runtime and landing on the
    /// exact column under the server's negotiated `LspPositionEncoding`.
    pub fn navigate_to_lsp_definition(
        &mut self,
        target: LspDefinitionNavTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = target.path else {
            self.report_warning(pinara_core::tr!(
                "workbench.build.lsp_unsupported_uri",
                uri = target.uri
            ));
            cx.notify();
            return;
        };
        self.navigate_to_lsp_location(
            path,
            JumpTarget::Definition(target.lsp_position, target.encoding),
            window,
            cx,
        );
    }

    fn navigate_to_lsp_location(
        &mut self,
        path: PathBuf,
        target: JumpTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tools_settings.open = false;
        self.build_panel.diagnostics.pending_navigation = Some(PendingDiagnosticNavigation {
            target_key: FilePathKey::from_path(&path),
            target,
            workspace_epoch: self.workspace_epoch,
        });
        self.open_path(path, window, cx);
    }

    pub fn restart_lsp_server(&mut self, cx: &mut Context<Self>) {
        self.reconcile_lsp_session(true, cx);
        cx.notify();
    }

    pub fn stop_lsp_server(&mut self, cx: &mut Context<Self>) {
        self.code_graph = None;
        self.lsp_state.service.stop_session_nowait();
        self.lsp_state.clear_binding();
        self.lsp_state.unavailable_reason =
            Some(pinara_core::tr!("workbench.build.lsp_stopped_reason").to_string());
        self.lsp_state.actionable_hint =
            Some(pinara_core::tr!("workbench.build.lsp_stopped_hint").to_string());
        self.build_panel.diagnostics.clear_lsp_diagnostics();
        self.sync_all_open_tab_diagnostics(cx);
        self.report_info(pinara_core::tr!("workbench.build.lsp_stopped_notice").to_string());
        cx.notify();
    }

    fn loose_file_lsp_root(&self) -> Option<PathBuf> {
        self.tabs
            .iter()
            .filter_map(|(id, tab)| {
                if tab.meta.is_untitled || self.ssh.files.contains_key(id) {
                    return None;
                }
                pinara_core::lsp_language_id_for_path(&tab.meta.path)?;
                tab.meta.path.parent()
            })
            .min()
            .map(Path::to_path_buf)
    }

    /// Prefer a configured build, then an existing database, then basic editor support.
    pub fn reconcile_lsp_session(&mut self, force_restart: bool, cx: &mut Context<Self>) {
        if !force_restart && !self.settings_ui.config_loaded {
            return;
        }
        // The initial scan can supply a database or a configured target. Wait for it
        // before auto-starting so that a trusted folder only starts one process.
        if !force_restart
            && self.cmake_project.inspecting
            && self.cmake_project.trust_state.is_trusted()
            && self.lsp_state.active_session_id.is_none()
        {
            return;
        }
        let scope = self
            .workspace
            .as_ref()
            .map(|ws| (ws.workspace_id, ws.root_path.clone()))
            .or_else(|| {
                self.loose_file_lsp_root()
                    .map(|root| (WorkspaceId(0), root))
            });
        let Some((workspace_id, workspace_root)) =
            scope.filter(|_| self.settings_ui.config.lsp_module_enabled)
        else {
            self.lsp_state.service.stop_session_nowait();
            self.lsp_state.clear_binding();
            self.lsp_state.unavailable_reason =
                Some(pinara_core::tr!("workbench.build.lsp_no_workspace_reason").to_string());
            self.lsp_state.actionable_hint = None;
            self.build_panel.diagnostics.clear_lsp_diagnostics();
            self.sync_all_open_tab_diagnostics(cx);
            return;
        };

        let workspace_epoch = self.workspace_epoch;

        #[cfg(test)]
        if let Some(override_cfg) = self.lsp_state.test_process_override.clone() {
            let derived = self.cmake_project.derived_compile_db.as_ref();
            let preset_name = derived
                .map(|d| d.target_identity.provider.short_badge().to_string())
                .or_else(|| self.cmake_project.selected_preset.clone());
            let target_name = derived
                .map(|d| d.target_identity.target_key.clone())
                .or_else(|| self.cmake_project.selected_target.clone());
            let build_dir = derived
                .map(|d| d.derived_dir.clone())
                .or_else(|| {
                    self.cmake_project
                        .file_api
                        .as_ref()
                        .map(|s| s.build_dir.clone())
                })
                .unwrap_or_else(|| workspace_root.clone());
            let entry_count = derived
                .map(|d| d.compile_commands.entry_count)
                .or_else(|| {
                    self.cmake_project
                        .file_api
                        .as_ref()
                        .map(|s| s.compile_commands.entry_count)
                })
                .unwrap_or(0);
            let conflicts = derived
                .map(|d| d.compile_commands.conflicting_files.clone())
                .or_else(|| {
                    self.cmake_project
                        .file_api
                        .as_ref()
                        .map(|s| s.compile_commands.conflicting_files.clone())
                })
                .unwrap_or_default();
            let target_key = format!(
                "test-lsp|ws={}|preset={}|target={}|build={}",
                workspace_id.0,
                preset_name.as_deref().unwrap_or(""),
                target_name.as_deref().unwrap_or(""),
                build_dir.display()
            );

            if !force_restart
                && self.lsp_state.bound_target_key.as_deref() == Some(target_key.as_str())
                && self.lsp_state.status.is_active()
            {
                return;
            }

            let session_id = self.lsp_state.alloc_session_id();
            self.lsp_state.active_session_id = Some(session_id);
            self.lsp_state.status = LspLifecycleStatus::Starting;
            self.lsp_state.bound_target_key = Some(target_key.clone());
            self.lsp_state.bound_preset = preset_name;
            self.lsp_state.bound_target = target_name;
            self.lsp_state.bound_compile_commands_dir = Some(build_dir);
            self.lsp_state.compile_commands_entry_count = entry_count;
            self.lsp_state.conflicting_files = conflicts;
            self.lsp_state.derived_origin = derived.map(|d| d.origin);
            self.lsp_state.unavailable_reason = None;
            self.lsp_state.actionable_hint = None;
            self.lsp_state.last_error = None;
            self.build_panel.diagnostics.clear_lsp_diagnostics();
            self.sync_all_open_tab_diagnostics(cx);

            self.lsp_state
                .service
                .start_session(LspStartSessionRequest {
                    session_id,
                    workspace_id,
                    workspace_epoch,
                    workspace_root,
                    config: override_cfg,
                    target_key: Some(target_key),
                    preferred_encodings: vec![
                        LspPositionEncoding::Utf16,
                        LspPositionEncoding::Utf8,
                    ],
                });
            return;
        }

        let clangd_exe = self.ready_tool_path(ToolKind::Clangd);
        let active_identity = self.active_build_target_identity();
        let plan = if self.workspace.is_none() {
            pinara_core::lsp_features::plan_editor_clangd_binding(
                &workspace_root,
                None,
                clangd_exe.as_deref(),
                None,
            )
        } else if self.cmake_project.ambiguous_entries {
            LspBindingPlan::Unavailable(LspBindingUnavailable {
                reason: pinara_core::tr!("workbench.build.build_ambiguous_entry_blocked")
                    .to_string(),
                actionable_hint: None,
                requires_trust: false,
                missing_clangd: false,
                missing_compile_commands: true,
            })
        } else {
            match self.active_build_provider() {
                Some(BuildProviderKind::KeilUvprojx | BuildProviderKind::Makefile) => {
                    if self.cmake_project.derived_compile_db.is_none()
                        && let Some(err_reason) = &self.cmake_project.derived_db_error
                    {
                        LspBindingPlan::Unavailable(LspBindingUnavailable {
                            reason: err_reason.clone(),
                            actionable_hint: None,
                            requires_trust: false,
                            missing_clangd: false,
                            missing_compile_commands: true,
                        })
                    } else {
                        plan_derived_clangd_binding(
                            &workspace_root,
                            self.cmake_project.trust_state,
                            clangd_exe.as_deref(),
                            self.cmake_project.derived_compile_db.as_ref(),
                            active_identity.as_ref(),
                        )
                    }
                }
                Some(BuildProviderKind::Cmake | BuildProviderKind::EspIdf) | None
                    if self.cmake_project.file_api.as_ref().is_none_or(|snapshot| {
                        !snapshot.compile_commands.is_ready_for_clangd()
                    }) =>
                {
                    let db = self.lsp_state.editor_compile_db.as_ref().filter(|db| {
                        let dir = db.path.parent();
                        dir == self.cmake_project.effective_build_dir.as_deref()
                            || dir == Some(workspace_root.as_path())
                            || dir == Some(workspace_root.join("build").as_path())
                    });
                    pinara_core::lsp_features::plan_editor_clangd_binding(
                        &workspace_root,
                        Some(self.cmake_project.trust_state),
                        clangd_exe.as_deref(),
                        db,
                    )
                }
                Some(BuildProviderKind::Cmake | BuildProviderKind::EspIdf) | None => {
                    let arm_gcc_exe = if self.cmake_project.project_config.build.is_esp_idf() {
                        None
                    } else {
                        self.resolved_provider_toolchains().arm_gcc_executable
                    };
                    plan_clangd_binding(
                        &workspace_root,
                        self.cmake_project.trust_state,
                        clangd_exe.as_deref(),
                        arm_gcc_exe.as_deref(),
                        self.cmake_project.file_api.as_ref(),
                        self.cmake_project.selected_preset.as_deref(),
                        self.cmake_project.selected_target.as_deref(),
                    )
                }
            }
        };

        match plan {
            LspBindingPlan::Unavailable(u) => {
                if self.lsp_state.active_session_id.is_some() {
                    self.lsp_state.service.stop_session_nowait();
                }
                self.lsp_state.clear_binding();
                self.lsp_state.unavailable_reason = Some(u.reason.clone());
                self.lsp_state.actionable_hint = u.actionable_hint.clone();
                self.build_panel.diagnostics.clear_lsp_diagnostics();
                self.sync_all_open_tab_diagnostics(cx);
                if force_restart {
                    self.report_error(pinara_core::tr!(
                        "workbench.build.lsp_start_failed_notice",
                        reason = u.reason
                    ));
                }
            }
            LspBindingPlan::Ready(ready) => {
                if !force_restart
                    && !self.settings_ui.config.lsp_auto_start
                    && !self.lsp_state.status.is_active()
                {
                    self.lsp_state.unavailable_reason = Some(
                        pinara_core::tr!("workbench.build.lsp_autostart_disabled_reason")
                            .to_string(),
                    );
                    return;
                }
                if !force_restart
                    && self.lsp_state.bound_target_key.as_deref() == Some(ready.target_key.as_str())
                    && self.lsp_state.status.is_active()
                {
                    return;
                }

                let proc_config = match ready.config.into_process_config() {
                    Ok(cfg) => cfg,
                    Err(err) => {
                        let msg = err.to_string();
                        self.lsp_state.status = LspLifecycleStatus::Failed {
                            reason: msg.clone(),
                        };
                        self.lsp_state.last_error = Some(msg.clone());
                        self.notices.error(msg);
                        cx.notify();
                        return;
                    }
                };

                let session_id = self.lsp_state.alloc_session_id();
                self.lsp_state.active_session_id = Some(session_id);
                self.lsp_state.status = LspLifecycleStatus::Starting;
                self.lsp_state.indexing_message = None;
                self.lsp_state.active_indexing_tokens = 0;
                self.lsp_state.bound_target_key = Some(ready.target_key.clone());
                self.lsp_state.bound_preset = ready.preset_name.clone();
                self.lsp_state.bound_target = ready.target_name.clone();
                self.lsp_state.bound_compile_commands_dir = ready.compile_commands_dir;
                self.lsp_state.compile_commands_entry_count = ready.compile_commands_entry_count;
                self.lsp_state.conflicting_files = ready.conflicting_files.clone();
                self.lsp_state.query_drivers = ready.query_drivers.clone();
                self.lsp_state.derived_origin = ready.derived_origin;
                self.lsp_state.unavailable_reason = None;
                self.lsp_state.actionable_hint = None;
                self.lsp_state.last_error = None;
                self.build_panel.diagnostics.clear_lsp_diagnostics();
                self.sync_all_open_tab_diagnostics(cx);

                self.lsp_state
                    .service
                    .start_session(LspStartSessionRequest {
                        session_id,
                        workspace_id,
                        workspace_epoch,
                        workspace_root,
                        config: proc_config,
                        target_key: Some(ready.target_key),
                        preferred_encodings: vec![
                            LspPositionEncoding::Utf16,
                            LspPositionEncoding::Utf8,
                        ],
                    });
            }
        }
    }

    fn handle_lsp_service_event(
        &mut self,
        event: LspServiceEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_epoch = self.workspace_epoch;
        let current_sid = self.lsp_state.active_session_id;

        match event {
            LspServiceEvent::LifecycleChanged {
                session_id,
                workspace_epoch,
                status,
                detail,
                ..
            } => {
                if workspace_epoch != current_epoch || current_sid != Some(session_id) {
                    return;
                }
                if let LspLifecycleStatus::Failed { reason } = &status {
                    self.lsp_state.last_error = Some(reason.clone());
                    self.report_error(pinara_core::tr!(
                        "workbench.build.lsp_failed_notice",
                        reason = reason
                    ));
                } else if status == LspLifecycleStatus::Ready {
                    self.lsp_state.last_error = None;
                    self.lsp_state.indexing_message = None;
                }
                if let Some(msg) = detail
                    && status == LspLifecycleStatus::Indexing
                {
                    self.lsp_state.indexing_message = Some(msg);
                }
                self.lsp_state.status = status;
                if self.lsp_state.status != LspLifecycleStatus::Starting {
                    self.resume_waiting_graph(window, cx);
                }
                cx.notify();
            }

            LspServiceEvent::Initialized {
                session_id,
                workspace_epoch,
                summary,
                resynced_documents,
                ..
            } => {
                if workspace_epoch != current_epoch || current_sid != Some(session_id) {
                    return;
                }
                self.lsp_state.server_name = summary.server_name.clone();
                self.lsp_state.server_version = summary.server_version.clone();
                self.lsp_state.position_encoding = summary.position_encoding;
                self.lsp_state.resynced_documents = resynced_documents;
                cx.notify();
            }

            LspServiceEvent::IndexingProgress {
                session_id,
                workspace_epoch,
                active_tokens,
                message,
                ..
            } => {
                if workspace_epoch != current_epoch || current_sid != Some(session_id) {
                    return;
                }
                self.lsp_state.active_indexing_tokens = active_tokens;
                self.lsp_state.indexing_message = if active_tokens > 0 { message } else { None };
                cx.notify();
            }

            LspServiceEvent::DiagnosticsPublished {
                session_id,
                workspace_epoch,
                params,
                encoding,
                ..
            } => {
                if workspace_epoch != current_epoch || current_sid != Some(session_id) {
                    return;
                }
                let doc_text = params.path.as_deref().and_then(|p| {
                    let doc_id = self.tab_strip.find_by_path(p)?;
                    self.tabs.get(&doc_id).map(|t| t.editor.snapshot_text(cx))
                });
                let converted = lsp_diagnostics_to_build_diagnostics(
                    &params,
                    doc_text.as_deref(),
                    encoding,
                    &mut self.build_panel.diagnostics.next_lsp_diag_id,
                );
                self.build_panel
                    .diagnostics
                    .replace_lsp_for_uri(params.uri, converted);
                self.sync_all_open_tab_diagnostics(cx);
                cx.notify();
            }

            LspServiceEvent::StderrChunk { .. } => {}

            LspServiceEvent::ServerCrashed {
                session_id,
                workspace_epoch,
                detail,
                ..
            } => {
                if workspace_epoch != current_epoch || current_sid != Some(session_id) {
                    return;
                }
                self.lsp_state.status = LspLifecycleStatus::Failed {
                    reason: detail.clone(),
                };
                self.lsp_state.last_error = Some(detail.clone());
                self.report_error(pinara_core::tr!(
                    "workbench.build.lsp_crashed_notice",
                    detail = detail
                ));
                cx.notify();
            }
        }
    }

    fn on_run_toolchain_probe(
        &mut self,
        _: &RunToolchainProbe,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tools_settings.open = true;
        self.start_toolchain_probe(window, cx);
    }

    fn on_run_cancellable_demo(
        &mut self,
        _: &RunCancellableDemo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let task_id = TaskId(self.next_task_id);
        self.next_task_id += 1;
        let cwd = self
            .workspace
            .as_ref()
            .map(|w| w.root_path.clone())
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let mut req = ProcessRequest::new(task_id, "powershell.exe", cwd)
            .args([
                "-NoProfile",
                "-Command",
                "1..15 | ForEach-Object { Write-Output ('[tick ' + $_ + '/15] ' + $env:PINARA_DEMO_MESSAGE); [Console]::Out.Flush(); Start-Sleep -Seconds 1 }",
            ])
            .timeout(Some(Duration::from_secs(30)));
        req.environment_overrides.insert(
            "PINARA_DEMO_MESSAGE".into(),
            pinara_core::tr!("workbench.build.demo_cancel_hint").into(),
        );
        self.start_process_request(
            pinara_core::tr!("workbench.build.demo_cancellable_process_label").to_string(),
            req,
            window,
            cx,
        );
    }

    fn on_cancel_task(
        &mut self,
        _: &CancelRunningTask,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.build_panel.running || self.build_panel.pending_build_after_save.is_some() {
            self.cancel_build(cx);
        }
        if self.cmake_project.configuring {
            self.cancel_cmake_configure(cx);
        }
        if let Some(token) = &self.active_cancel {
            token.cancel();
            self.push_log(pinara_core::tr!(
                "workbench.build.process_log_cancel_requested"
            ));
            cx.notify();
        }
    }

    // Render helpers (`#[inline(never)]` + `AnyElement` keeps Windows debug stack frames small)
    #[inline(never)]
    fn render_sidebar(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let (view_ix, body) = match self.sidebar_view {
            SidebarView::Files => (0usize, self.render_files_sidebar_view(window, cx)),
            SidebarView::Search => (1usize, render_workspace_search_view(self, cx)),
            SidebarView::Git => (2usize, render_git_sidebar_view(self, window, cx)),
            SidebarView::Cmake => (3usize, render_cmake_sidebar_view(self, window, cx)),
            SidebarView::Ssh => (4usize, self.render_ssh_sidebar(cx)),
        };
        v_flex()
            .size_full()
            .child(motion::tab_body_fade(("sidebar-view-body", view_ix), body))
            .into_any_element()
    }

    #[inline(never)]
    fn render_files_sidebar_view(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        const ROW_HEIGHT: f32 = 24.0;
        const BASE_LEFT: f32 = 8.0;
        const INDENT_STEP: f32 = 16.0;
        const CHEVRON_W: f32 = 14.0;

        let is_dark = cx.theme().is_dark();
        let border_color = cx.theme().sidebar_border;
        let muted_fg = cx.theme().muted_foreground;
        let sidebar_accent = cx.theme().sidebar_accent;
        let primary = cx.theme().primary;
        let warning = cx.theme().warning;
        let guide_base = if is_dark {
            border_color.opacity(0.9)
        } else {
            border_color.opacity(0.95)
        };
        let guide_active = if is_dark {
            primary.opacity(0.55)
        } else {
            primary.opacity(0.42)
        };
        let parent_row_bg = if is_dark {
            sidebar_accent.opacity(0.75)
        } else {
            sidebar_accent.opacity(0.65)
        };
        let compact_leaf_pill_bg = if is_dark {
            primary.opacity(0.22)
        } else {
            primary.opacity(0.12)
        };

        let root_title = self
            .workspace
            .as_ref()
            .map(|w| w.root_name.clone())
            .unwrap_or_else(|| pinara_core::tr!("workbench.window.no_folder_open").to_string());
        let markers = self
            .workspace
            .as_ref()
            .map(|w| w.markers.summary_badges())
            .unwrap_or_default();
        let has_cmake_markers = !markers.is_empty();
        let header_tooltip = self.workspace.as_ref().map(|w| {
            let base = w.root_path.display().to_string();
            if markers.is_empty() {
                pinara_core::tr!("workbench.window.workspace_header_tooltip", path = base)
            } else {
                format!("{base} · {}", markers.join(" / "))
            }
        });
        let has_workspace = self.workspace.is_some();
        let new_entry_open = self.new_entry.is_some();
        let new_entry_is_dir = self
            .new_entry
            .as_ref()
            .map(|d| d.is_dir)
            .unwrap_or(self.last_new_entry_is_dir);
        let can_locate_active = self
            .active_tab_path()
            .is_some_and(|p| self.is_path_in_workspace(p));

        let view = cx.entity();
        let view_for_menu = view.clone();

        let row_meta = self.tree_row_meta.clone();
        let row_meta_menu = row_meta.clone();

        let active_file_key: Option<String> = self
            .active_tab()
            .filter(|t| !t.meta.is_untitled)
            .map(|t| FilePathKey::from_path(&t.meta.path).as_str().to_string());
        let dirty_file_keys: std::rc::Rc<HashSet<String>> = std::rc::Rc::new(
            self.tab_strip
                .tabs()
                .iter()
                .filter(|t| t.dirty && !t.is_untitled)
                .map(|t| t.key.as_str().to_string())
                .collect(),
        );

        let selected_tree_id: Option<String> = self
            .tree_state
            .read(cx)
            .selected_item()
            .map(|item| item.id.to_string());
        let selected_is_expanded_dir = self
            .tree_state
            .read(cx)
            .selected_entry()
            .is_some_and(|entry| entry.is_folder() && entry.is_expanded());

        let focus_id = selected_tree_id.as_deref().or(active_file_key.as_deref());
        let mut active_branch_ids: HashSet<String> = HashSet::new();
        let mut direct_parent_id: Option<String> = None;
        if let Some(fid) = focus_id {
            if let Some(meta) = row_meta.get(fid) {
                for anc in &meta.ancestor_row_ids {
                    active_branch_ids.insert(anc.clone());
                }
                direct_parent_id = meta.ancestor_row_ids.last().cloned();
            }
            if selected_tree_id.as_deref() == Some(fid) && selected_is_expanded_dir {
                active_branch_ids.insert(fid.to_string());
            }
        }
        if let Some(af_id) = active_file_key.as_deref()
            && let Some(meta) = row_meta.get(af_id)
        {
            for anc in &meta.ancestor_row_ids {
                active_branch_ids.insert(anc.clone());
            }
        }
        let active_branch_ids = std::rc::Rc::new(active_branch_ids);

        let show_git_tree =
            self.settings_ui.config.git_enabled && self.settings_ui.config.git_show_tree_status;
        let git_file_statuses = self.git_panel.file_statuses.clone();
        let git_dirty_dirs = self.git_panel.dirty_dirs.clone();
        let git_repo_root = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone());
        let tree_indent_guides = self.settings_ui.config.tree_indent_guides;
        let tree_full_name_on_hover = self.settings_ui.config.tree_full_name_on_hover;
        let show_file_details = self.settings_ui.config.show_file_details;
        let tooltip_runtime = self.runtime.handle().clone();
        let tree_count_label = self
            .workspace
            .as_ref()
            .filter(|_| self.settings_ui.config.show_tree_file_counts)
            .map(|ws| {
                let (dirs, files) = count_loaded_tree_entries(ws);
                pinara_core::tr!("workbench.window.tree_counts", files = files, dirs = dirs)
            });
        let show_outline = self.settings_ui.config.show_outline;
        let last_tree_expand = self.last_tree_expand.clone();
        let new_entry_row = motion::collapsible_reveal(
            "sidebar-new-entry-row",
            new_entry_open,
            window,
            cx,
            |_window, _cx| {
                h_flex()
                    .w_full()
                    .px_2()
                    .pb_1()
                    .gap_1p5()
                    .items_center()
                    .child(
                        if new_entry_is_dir {
                            PinaraIcon::Folder
                        } else {
                            PinaraIcon::FileText
                        }
                        .sized(15.)
                        .text_color(muted_fg),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.new_entry_input).xsmall()),
                    )
                    .into_any_element()
            },
        );
        let outline_section =
            show_outline.then(|| render_outline_sidebar_section(self, window, cx));

        v_flex()
            .w_full()
            .flex_1()
            .min_h_0()
            // Compact project header (green monogram + project switcher + crisp tree action icons)
            .child(
                h_flex()
                    .w_full()
                    .h(px(32.))
                    .flex_shrink_0()
                    .pl_2p5()
                    .pr_1p5()
                    .gap_1()
                    .items_center()
                    .justify_between()
                    .child(
                        Button::new("sidebar-project-title")
                            .ghost()
                            .small()
                            .compact()
                            .flex_1()
                            .min_w_0()
                            .justify_start()
                            .when_some(header_tooltip, |btn, tip| btn.tooltip(tip))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.on_open_folder(&OpenFolder, window, cx);
                            }))
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .min_w_0()
                                    .flex_1()
                                    .child(if has_workspace {
                                        ui::project_avatar(&root_title, has_cmake_markers, cx)
                                    } else {
                                        PinaraIcon::FolderOpen
                                            .sized(17.)
                                            .text_color(muted_fg)
                                            .into_any_element()
                                    })
                                    .child(
                                        div()
                                            .text_size(rems(13. / 16.))
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .truncate()
                                            .child(root_title),
                                    )
                                    .child(PinaraIcon::ChevronDown.sized(14.).text_color(muted_fg)),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_0p5()
                            .items_center()
                            .flex_shrink_0()
                            .child(
                                Button::new("tree-new-file")
                                    .ghost()
                                    .with_size(px(ui::ICON_BTN_TOOLBAR))
                                    .disabled(!has_workspace)
                                    .icon(PinaraIcon::FilePlus)
                                    .tooltip(pinara_core::tr!("workbench.window.tooltip_new_file"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.begin_new_entry(false, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("tree-new-folder")
                                    .ghost()
                                    .with_size(px(ui::ICON_BTN_TOOLBAR))
                                    .disabled(!has_workspace)
                                    .icon(PinaraIcon::FolderPlus)
                                    .tooltip(pinara_core::tr!(
                                        "workbench.window.tooltip_new_folder"
                                    ))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.begin_new_entry(true, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("tree-collapse-all")
                                    .ghost()
                                    .with_size(px(ui::ICON_BTN_TOOLBAR))
                                    .disabled(!has_workspace)
                                    .icon(PinaraIcon::CollapseAll)
                                    .tooltip(pinara_core::tr!(
                                        "workbench.window.tooltip_collapse_all"
                                    ))
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.collapse_all_tree_dirs(cx);
                                    })),
                            )
                            .child(
                                Button::new("tree-refresh")
                                    .ghost()
                                    .with_size(px(ui::ICON_BTN_TOOLBAR))
                                    .disabled(!has_workspace)
                                    .icon(PinaraIcon::Refresh)
                                    .tooltip(pinara_core::tr!(
                                        "workbench.window.tooltip_refresh_tree"
                                    ))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.refresh_workspace(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("tree-locate-active")
                                    .ghost()
                                    .with_size(px(ui::ICON_BTN_TOOLBAR))
                                    .disabled(!can_locate_active)
                                    .icon(PinaraIcon::Locate)
                                    .tooltip(pinara_core::tr!(
                                        "workbench.window.tooltip_locate_active"
                                    ))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.locate_active_file_in_tree(window, cx);
                                    })),
                            ),
                    ),
            )
            .when_some(tree_count_label, |el, count_text| {
                el.child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .pb_0p5()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(rems(11. / 16.))
                                .text_color(muted_fg)
                                .child(count_text),
                        ),
                )
            })
            .children(new_entry_row)
            // Hierarchical file tree or empty prompt
            .child(if has_workspace {
                div()
                    .id("workspace-file-tree-host")
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .py_1()
                    .child(
                        tree(&self.tree_state, move |ix, entry, selected, window, cx| {
                            let id_str = entry.item().id.as_ref();
                            let label_str = entry.item().label.as_ref();
                            let is_placeholder = is_placeholder_tree_id(id_str);
                            let meta = row_meta.get(id_str);
                            let is_dir =
                                meta.map(|m| m.is_dir).unwrap_or_else(|| entry.is_folder());
                            let is_dimmed = is_placeholder || meta.is_some_and(|m| m.is_dimmed);
                            let depth = entry.depth();
                            let indent = px(BASE_LEFT + depth as f32 * INDENT_STEP);

                            let is_active_branch = active_branch_ids.contains(id_str);
                            let is_direct_parent =
                                !selected && direct_parent_id.as_deref() == Some(id_str);
                            let is_active_open_file =
                                !is_dir && active_file_key.as_deref() == Some(id_str);
                            let is_dirty_file = !is_dir && dirty_file_keys.contains(id_str);

                            let chevron = if is_placeholder || !is_dir {
                                div().w(px(CHEVRON_W)).flex_shrink_0().into_any_element()
                            } else {
                                let chevron_color = if is_active_branch || selected {
                                    cx.theme().foreground.opacity(0.78)
                                } else {
                                    muted_fg.opacity(0.85)
                                };
                                div()
                                    .w(px(CHEVRON_W))
                                    .flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .justify_center()
                                    .child(motion::animated_chevron(
                                        SharedString::from(format!("tree-dir-{id_str}")),
                                        entry.is_expanded(),
                                        14.,
                                        chevron_color,
                                        window,
                                        cx,
                                    ))
                                    .into_any_element()
                            };

                            let kind_icon = if is_placeholder {
                                None
                            } else if is_dir {
                                Some(ui::folder_icon(
                                    entry.is_expanded(),
                                    is_dimmed,
                                    is_active_branch || selected,
                                    cx,
                                ))
                            } else {
                                Some(ui::file_type_icon(label_str, cx))
                            };

                            // Render compacted directory segments (`apps / pinara`) with a muted slash
                            // and a subtle highlight pill on the trailing segment when active/parent.
                            let label_element: AnyElement = if let Some(m) =
                                meta.filter(|m| m.is_dir && m.segments.len() > 1)
                            {
                                let last_ix = m.segments.len() - 1;
                                let emphasize_leaf = selected || is_direct_parent;
                                let mut seg_row =
                                    h_flex().flex_1().min_w_0().items_center().overflow_hidden();
                                for (seg_ix, seg) in m.segments.iter().enumerate() {
                                    if seg_ix > 0 {
                                        seg_row = seg_row.child(
                                            div()
                                                .px(px(3.))
                                                .text_size(rems(12. / 16.))
                                                .text_color(muted_fg.opacity(0.6))
                                                .child("/"),
                                        );
                                    }
                                    let is_last = seg_ix == last_ix;
                                    seg_row = seg_row.child(
                                        div()
                                            .text_size(rems(13. / 16.))
                                            .truncate()
                                            .when(is_last && emphasize_leaf, |d| {
                                                d.px(px(4.))
                                                    .py(px(0.5))
                                                    .rounded(px(4.))
                                                    .bg(compact_leaf_pill_bg)
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            })
                                            .when(is_dimmed && !selected, |d| {
                                                d.text_color(muted_fg)
                                            })
                                            .child(seg.clone()),
                                    );
                                }
                                seg_row.into_any_element()
                            } else {
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(rems(13. / 16.))
                                    .truncate()
                                    .when(
                                        (selected || is_active_open_file || is_direct_parent)
                                            && !is_placeholder,
                                        |d| d.font_weight(gpui_kit::FontWeight::MEDIUM),
                                    )
                                    .when(is_dimmed && !selected, |d| d.text_color(muted_fg))
                                    .child(entry.item().label.clone())
                                    .into_any_element()
                            };

                            let git_status = if show_git_tree && !is_dir && !is_placeholder {
                                git_file_statuses.get(id_str).copied()
                            } else {
                                None
                            };
                            let git_dir_dirty = show_git_tree
                                && is_dir
                                && !is_placeholder
                                && git_dirty_dirs.contains(id_str);
                            let git_badge_color = git_status.map(|k| match k {
                                GitChangeKind::Added | GitChangeKind::Untracked => {
                                    cx.theme().success
                                }
                                GitChangeKind::Modified
                                | GitChangeKind::Renamed
                                | GitChangeKind::Copied => cx.theme().warning,
                                GitChangeKind::Deleted | GitChangeKind::Conflicted => {
                                    cx.theme().danger
                                }
                            });

                            let trailing_dot = if let Some(st) = git_status {
                                Some(
                                    h_flex()
                                        .gap_1()
                                        .items_center()
                                        .flex_shrink_0()
                                        .when(is_dirty_file, |r| {
                                            r.child(div().size(px(6.)).rounded_full().bg(warning))
                                        })
                                        .child(
                                            div()
                                                .text_size(rems(10.5 / 16.))
                                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                .text_color(git_badge_color.unwrap_or(warning))
                                                .child(st.badge()),
                                        )
                                        .into_any_element(),
                                )
                            } else if is_dirty_file {
                                Some(
                                    div()
                                        .size(px(6.))
                                        .rounded_full()
                                        .flex_shrink_0()
                                        .bg(warning)
                                        .into_any_element(),
                                )
                            } else if git_dir_dirty {
                                Some(
                                    div()
                                        .size(px(5.))
                                        .rounded_full()
                                        .flex_shrink_0()
                                        .bg(warning.opacity(0.85))
                                        .into_any_element(),
                                )
                            } else if is_active_open_file && !selected {
                                Some(
                                    div()
                                        .size(px(5.))
                                        .rounded_full()
                                        .flex_shrink_0()
                                        .bg(primary.opacity(0.75))
                                        .into_any_element(),
                                )
                            } else {
                                None
                            };

                            let view_click = view.clone();
                            let open_file_path =
                                meta.and_then(|m| (!m.is_dir).then(|| m.path.clone()));
                            let ancestor_ids = meta.map(|m| m.ancestor_row_ids.as_slice());
                            let now = cx.background_executor().now();
                            let recent_expand_gen =
                                last_tree_expand
                                    .as_ref()
                                    .and_then(|(dir_id, expand_gen, at)| {
                                        (now.saturating_duration_since(*at)
                                            < Duration::from_millis(220)
                                            && ancestor_ids
                                                .is_some_and(|ids| ids.iter().any(|a| a == dir_id)))
                                        .then_some(*expand_gen)
                                    });

                            let tooltip_name = tree_full_name_on_hover.then(|| label_str.to_owned());
                            let tooltip_path = meta
                                .filter(|m| show_file_details && !m.is_dir && !is_placeholder)
                                .map(|m| m.path.clone());
                            let row_inner = div()
                                .id(SharedString::from(format!("file-tree-content-{id_str}")))
                                .when(
                                    !is_placeholder && (tooltip_name.is_some() || tooltip_path.is_some()),
                                    |row| {
                                        let runtime = tooltip_runtime.clone();
                                        row.tooltip(move |window, cx| {
                                            file_preferences::file_tooltip(
                                                tooltip_name.clone(),
                                                tooltip_path.clone(),
                                                runtime.clone(),
                                                window,
                                                cx,
                                            )
                                        })
                                    },
                                )
                                .relative()
                                .w_full()
                                .h(rems(ROW_HEIGHT / 16.))
                                .children((0..if tree_indent_guides { depth } else { 0 }).map(|lvl| {
                                    let is_branch_guide = ancestor_ids
                                        .and_then(|ids| ids.get(lvl))
                                        .is_some_and(|aid| active_branch_ids.contains(aid));
                                    div()
                                        .absolute()
                                        .top_0()
                                        .bottom_0()
                                        .left(px(BASE_LEFT + lvl as f32 * INDENT_STEP + 6.5))
                                        .w(px(1.))
                                        .bg(if is_branch_guide {
                                            guide_active
                                        } else {
                                            guide_base
                                        })
                                }))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .h_full()
                                        .pl(indent)
                                        .pr_2()
                                        .gap_1()
                                        .items_center()
                                        .min_w_0()
                                        .child(chevron)
                                        .children(kind_icon)
                                        .child(label_element)
                                        .children(trailing_dot),
                                );

                            let row_content: AnyElement = if let Some(expand_gen) =
                                recent_expand_gen
                            {
                                div()
                                    .w_full()
                                    .h(px(ROW_HEIGHT))
                                    .overflow_hidden()
                                    .child(
                                        row_inner.with_animation(
                                            SharedString::from(format!(
                                                "tree-row-reveal-{expand_gen}-{id_str}"
                                            )),
                                            Animation::new(Duration::from_millis(150))
                                                .with_easing(ease_out_quint()),
                                            |el, d| {
                                                let d = d.clamp(0.0, 1.0);
                                                el.opacity(0.2 + 0.8 * d).mt(px(-4.0 * (1.0 - d)))
                                            },
                                        ),
                                    )
                                    .into_any_element()
                            } else {
                                row_inner.into_any_element()
                            };

                            ListItem::new(ix)
                                .mx(px(6.))
                                .h(px(ROW_HEIGHT))
                                .px_0()
                                .py_0()
                                .rounded(px(6.))
                                .when(is_direct_parent && !is_placeholder, |item| {
                                    item.bg(parent_row_bg)
                                })
                                .child(row_content)
                                .when_some(open_file_path, |item, path| {
                                    item.on_click(move |event, window, cx| {
                                        view_click.update(cx, |this, cx| {
                                            if matches!(event, gpui_kit::ClickEvent::Mouse(click) if click.down.click_count == 1)
                                                && this.settings_ui.config.preview_tabs
                                            {
                                                this.open_pane_preview(path.clone(), window, cx);
                                            } else {
                                                this.open_permanent_pane_path(path.clone(), window, cx);
                                            }
                                        });
                                    })
                                })
                        })
                        .context_menu(
                            move |_ix, entry, mut menu, _window, _cx| {
                                let id_str = entry.item().id.as_ref();
                                if is_placeholder_tree_id(id_str) {
                                    return menu;
                                }
                                let Some(meta) = row_meta_menu.get(id_str).cloned() else {
                                    return menu;
                                };
                                let entry_path = meta.path.clone();
                                let parent_dir = if meta.is_dir {
                                    entry_path.clone()
                                } else {
                                    entry_path
                                        .parent()
                                        .map(Path::to_path_buf)
                                        .unwrap_or_else(|| entry_path.clone())
                                };

                                if meta.is_dir {
                                    let v_nf = view_for_menu.clone();
                                    let p_nf = parent_dir.clone();
                                    let v_nd = view_for_menu.clone();
                                    let p_nd = parent_dir.clone();
                                    let v_rf = view_for_menu.clone();
                                    let p_rf = entry_path.clone();
                                    menu = menu
                                        .item(
                                            PopupMenuItem::new(pinara_core::tr!(
                                                "workbench.window.menu_new_file"
                                            ))
                                            .on_click(move |_, window, cx| {
                                                v_nf.update(cx, |this, cx| {
                                                    this.begin_new_entry_in(
                                                        p_nf.clone(),
                                                        false,
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }),
                                        )
                                        .item(
                                            PopupMenuItem::new(pinara_core::tr!(
                                                "workbench.window.menu_new_folder"
                                            ))
                                            .on_click(move |_, window, cx| {
                                                v_nd.update(cx, |this, cx| {
                                                    this.begin_new_entry_in(
                                                        p_nd.clone(),
                                                        true,
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }),
                                        )
                                        .separator()
                                        .item(
                                            PopupMenuItem::new(pinara_core::tr!(
                                                "workbench.window.menu_refresh_dir"
                                            ))
                                            .on_click(move |_, window, cx| {
                                                v_rf.update(cx, |this, cx| {
                                                    if let Some(ws) = this.workspace.as_ref() {
                                                        let epoch = ws.epoch;
                                                        let key = FilePathKey::from_path(&p_rf);
                                                        this.load_directory_children(
                                                            epoch,
                                                            p_rf.clone(),
                                                            key,
                                                            window,
                                                            cx,
                                                        );
                                                    }
                                                });
                                            }),
                                        );
                                } else {
                                    let v_open = view_for_menu.clone();
                                    let p_open = entry_path.clone();
                                    menu =
                                        menu.item(
                                            PopupMenuItem::new(pinara_core::tr!(
                                                "workbench.window.menu_open_in_tab"
                                            ))
                                            .on_click(move |_, window, cx| {
                                                v_open.update(cx, |this, cx| {
                                                    this.open_permanent_pane_path(p_open.clone(), window, cx);
                                                });
                                            }),
                                        );
                                    if let Some(repo) = git_repo_root.as_ref()
                                        && let Ok(rel) = entry_path.strip_prefix(repo)
                                    {
                                        let rel_str = rel.to_string_lossy().replace('\\', "/");
                                        let v_diff = view_for_menu.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new(pinara_core::tr!(
                                                "workbench.window.menu_view_git_diff_head"
                                            ))
                                            .on_click(move |_, window, cx| {
                                                v_diff.update(cx, |this, cx| {
                                                    this.open_git_file_diff(
                                                        rel_str.clone(),
                                                        None,
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }),
                                        );
                                    }
                                }

                                let v_ren = view_for_menu.clone();
                                let p_ren = entry_path.clone();
                                let ren_is_dir = meta.is_dir;
                                let v_cp = view_for_menu.clone();
                                let cp_path = entry_path.clone();
                                let v_abs = view_for_menu.clone();
                                let abs_path = entry_path.clone();
                                let v_exp = view_for_menu.clone();
                                let p_exp = entry_path.clone();
                                let v_del = view_for_menu.clone();
                                let p_del = entry_path;

                                menu.separator()
                                    .item(
                                        PopupMenuItem::new(pinara_core::tr!(
                                            "workbench.window.menu_rename"
                                        ))
                                        .on_click(
                                            move |_, window, cx| {
                                                v_ren.update(cx, |this, cx| {
                                                    this.begin_rename_entry(
                                                        p_ren.clone(),
                                                        ren_is_dir,
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            },
                                        ),
                                    )
                                    .item(
                                        PopupMenuItem::new(pinara_core::tr!(
                                            "workbench.window.menu_copy_rel_path"
                                        ))
                                        .on_click(
                                            move |_, _, cx| {
                                                v_cp.update(cx, |this, cx| {
                                                    this.copy_tree_path(&cp_path, true, cx);
                                                });
                                            },
                                        ),
                                    )
                                    .item(
                                        PopupMenuItem::new(pinara_core::tr!(
                                            "workbench.file_preferences.copy_absolute"
                                        ))
                                        .on_click(move |_, _, cx| {
                                            v_abs.update(cx, |this, cx| {
                                                this.copy_tree_path(&abs_path, false, cx);
                                            });
                                        }),
                                    )
                                    .item(
                                        PopupMenuItem::new(pinara_core::tr!(
                                            "workbench.window.menu_reveal_in_explorer"
                                        ))
                                        .on_click(
                                            move |_, _, cx| {
                                                v_exp.update(cx, |this, cx| {
                                                    this.reveal_entry_in_explorer(
                                                        p_exp.clone(),
                                                        cx,
                                                    );
                                                });
                                            },
                                        ),
                                    )
                                    .separator()
                                    .item(
                                        PopupMenuItem::new(pinara_core::tr!(
                                            "workbench.window.menu_delete"
                                        ))
                                        .on_click(
                                            move |_, window, cx| {
                                                v_del.update(cx, |this, cx| {
                                                    this.delete_tree_entry(
                                                        p_del.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            },
                                        ),
                                    )
                            },
                        ),
                    )
                    .into_any_element()
            } else {
                ui::empty_state(
                    pinara_core::tr!("workbench.window.empty_no_workspace_title"),
                    pinara_core::tr!("workbench.window.empty_no_workspace_hint"),
                    Button::new("empty-open-folder")
                        .primary()
                        .small()
                        .label(pinara_core::tr!("workbench.window.open_folder"))
                        .tooltip(pinara_core::tr!("workbench.window.open_folder_shortcut"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.on_open_folder(&OpenFolder, window, cx);
                        })),
                    cx,
                )
            })
            .children(outline_section)
            .into_any_element()
    }

    #[inline(never)]
    fn render_file_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        self.render_workbench_tabs(cx)
    }

    #[inline(never)]
    fn render_editor_area(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.git_panel.log.open_in_editor {
            return render_git_log_view(self, window, cx);
        }
        let overlay_bars = render_editor_overlay_bars(self, window, cx);
        let blame_bar = render_blame_status_bar(self, window, cx);
        let panes = self.render_editor_panes(window, cx);
        v_flex()
            .size_full()
            .min_w_0()
            .children(overlay_bars)
            .children(blame_bar)
            .child(
                div()
                    .id("editor-host")
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .child(panes),
            )
            .into_any_element()
    }

    #[inline(never)]
    fn render_editor_welcome_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let fg = theme.foreground;
        let muted_fg = theme.muted_foreground;
        let hover_bg = theme.list_hover;
        let has_workspace = self.workspace.is_some();
        let has_last_closed = self.last_closed_path.is_some();
        let embedded_enabled = self.settings_ui.config.embedded_module_enabled;
        let git_enabled = self.settings_ui.config.git_enabled;

        let subtitle: SharedString = if has_workspace {
            pinara_core::tr!("workbench.window.welcome_hint").into()
        } else {
            format!(
                "v{} · {}",
                env!("CARGO_PKG_VERSION"),
                pinara_core::tr!("workbench.window.welcome_subtitle")
            )
            .into()
        };

        use commands::Command;
        let row = |id, icon, label, command: Command| {
            let shortcut = command.effective_key(cx).map(commands::display_key);
            Self::render_welcome_shortcut_row(
                id,
                icon,
                label,
                shortcut,
                fg,
                muted_fg,
                hover_bg,
                cx.listener(move |this, _, window, cx| match command {
                    Command::OpenCmakeProject => this.open_cmake_project_panel(window, cx),
                    Command::OpenGitPanel => this.open_git_sidebar(window, cx),
                    Command::OpenToolSettings => this.open_settings_modal(None, window, cx),
                    Command::Pane(panes::PaneCommand::ReopenClosed) => {
                        this.reopen_last_or_reload(window, cx)
                    }
                    _ => command.run(this, window, cx),
                }),
            )
        };
        let mut start_rows = vec![
            row(
                "welcome-open-folder",
                PinaraIcon::FolderOpen,
                pinara_core::tr!("workbench.window.open_folder"),
                Command::OpenFolder,
            ),
            row(
                "welcome-open-file",
                PinaraIcon::FileText,
                pinara_core::tr!("workbench.window.menu_open_file"),
                Command::OpenFile,
            ),
            row(
                "welcome-new-tab",
                PinaraIcon::FilePlus,
                pinara_core::tr!("workbench.window.menu_new_untitled"),
                Command::NewUntitledFile,
            ),
        ];
        if has_last_closed {
            start_rows.push(row(
                "welcome-reopen",
                PinaraIcon::Restore,
                pinara_core::tr!("workbench.window.reopen_last_file"),
                Command::Pane(panes::PaneCommand::ReopenClosed),
            ));
        }
        if self.settings_ui.config.remember_recent_folders {
            start_rows.push(row(
                "welcome-folders",
                PinaraIcon::FolderOpen,
                Command::RecentFolders.label(),
                Command::RecentFolders,
            ));
        }
        if self.settings_ui.config.remember_recent_files {
            start_rows.push(row(
                "welcome-files",
                PinaraIcon::Files,
                Command::RecentFiles.label(),
                Command::RecentFiles,
            ));
        }
        let mut tool_rows = vec![
            row(
                "welcome-commands",
                PinaraIcon::Terminal,
                commands::Command::Palette.label(),
                Command::Palette,
            ),
            row(
                "welcome-quick-open",
                PinaraIcon::Files,
                commands::Command::QuickOpen.label(),
                Command::QuickOpen,
            ),
            row(
                "welcome-find-in-files",
                PinaraIcon::Search,
                pinara_core::tr!("workbench.window.welcome_find_in_files"),
                Command::SearchFiles,
            ),
        ];
        if embedded_enabled {
            tool_rows.push(row(
                "welcome-cmake-project",
                PinaraIcon::FileCmake,
                pinara_core::tr!("workbench.window.welcome_cmake_build"),
                Command::OpenCmakeProject,
            ));
        }
        if git_enabled {
            tool_rows.push(row(
                "welcome-git-panel",
                PinaraIcon::GitBranch,
                pinara_core::tr!("workbench.window.welcome_git_scm"),
                Command::OpenGitPanel,
            ));
        }
        tool_rows.push(row(
            "welcome-toggle-terminal",
            PinaraIcon::Terminal,
            pinara_core::tr!("workbench.window.welcome_toggle_terminal"),
            Command::ToggleTerminal,
        ));
        if embedded_enabled {
            tool_rows.push(row(
                "welcome-serial-monitor",
                PinaraIcon::Serial,
                pinara_core::tr!("workbench.window.welcome_serial_monitor"),
                Command::OpenSerialPanel,
            ));
        }
        tool_rows.push(row(
            "welcome-toggle-sidebar",
            PinaraIcon::SidebarOpen,
            pinara_core::tr!("workbench.window.welcome_toggle_sidebar"),
            Command::ToggleSidebar,
        ));
        tool_rows.push(row(
            "welcome-settings",
            PinaraIcon::Settings,
            pinara_core::tr!("workbench.window.welcome_settings"),
            Command::OpenToolSettings,
        ));

        v_flex()
            .id("editor-welcome-view")
            .w_full()
            .flex_1()
            .min_h_0()
            .px_6()
            .py_5()
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .id("editor-welcome-column")
                    .w(px(340.))
                    .max_w(relative(1.0))
                    .max_h(relative(1.0))
                    .overflow_y_scrollbar()
                    .child(
                        v_flex()
                            .w_full()
                            .px(px(10.))
                            .pb(px(14.))
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_size(rems(19. / 16.))
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(fg)
                                    .child("Pinara"),
                            )
                            .child(
                                div()
                                    .text_size(rems(12. / 16.))
                                    .text_color(muted_fg)
                                    .child(subtitle),
                            ),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .gap(px(2.))
                            .child(
                                div()
                                    .px(px(10.))
                                    .pb(px(4.))
                                    .text_size(rems(11. / 16.))
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(muted_fg)
                                    .child(pinara_core::tr!(
                                        "workbench.window.welcome_section_start"
                                    )),
                            )
                            .children(start_rows),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .mt(px(12.))
                            .gap(px(2.))
                            .child(
                                div()
                                    .px(px(10.))
                                    .pb(px(4.))
                                    .text_size(rems(11. / 16.))
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(muted_fg)
                                    .child(pinara_core::tr!(
                                        "workbench.window.welcome_section_tools"
                                    )),
                            )
                            .children(tool_rows),
                    ),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_welcome_shortcut_row(
        id: &'static str,
        icon: PinaraIcon,
        label: &'static str,
        shortcut: Option<String>,
        fg: gpui_kit::Hsla,
        muted_fg: gpui_kit::Hsla,
        hover_bg: gpui_kit::Hsla,
        on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        h_flex()
            .id(id)
            .w_full()
            .h(px(32.))
            .px(px(10.))
            .gap(px(10.))
            .rounded(px(6.))
            .items_center()
            .justify_between()
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(on_click)
            .child(
                h_flex()
                    .min_w_0()
                    .flex_1()
                    .items_center()
                    .gap(px(10.))
                    .child(icon.sized(15.).flex_shrink_0().text_color(muted_fg))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(rems(13. / 16.))
                            .text_color(fg)
                            .child(label),
                    ),
            )
            .when_some(shortcut, |row, keys| row.child(Kbd::label(keys)))
            .into_any_element()
    }

    #[inline(never)]
    fn sidebar_toggle(&self, cx: &mut Context<Self>) -> Button {
        Button::new("btn-toggle-sidebar")
            .ghost()
            .with_size(px(ui::ICON_BTN_HEADER))
            .icon(if self.sidebar_visible {
                PinaraIcon::SidebarOpen
            } else {
                PinaraIcon::SidebarClosed
            })
            .tooltip(pinara_core::tr!("workbench.window.tooltip_toggle_sidebar"))
            .on_click(cx.listener(|this, _, window, cx| {
                this.on_toggle_sidebar(&ToggleSidebar, window, cx);
            }))
    }

    #[inline(never)]
    fn render_activity_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let settings = Button::new("btn-status-settings")
            .ghost()
            .with_size(px(ui::ICON_BTN_HEADER))
            .icon(PinaraIcon::Settings)
            .when(self.settings_ui.open, |b| b.bg(cx.theme().accent))
            .tooltip(pinara_core::tr!(
                "panels.status_bar.settings_tooltip",
                summary = self.tools_settings.status_bar_summary()
            ))
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_settings_modal(window, cx);
            }));

        v_flex()
            .id("workbench-activity-bar")
            .w(px(ACTIVITY_BAR_WIDTH_PX))
            .h_full()
            .flex_shrink_0()
            .items_center()
            .pt(px(6.))
            .pb(px(6.))
            .child(
                h_flex()
                    .h(px(TITLEBAR_HEIGHT_PX))
                    .flex_shrink_0()
                    .child(self.sidebar_toggle(cx)),
            )
            .child(
                v_flex()
                    .id("activity-bar-views")
                    .flex_1()
                    .min_h_0()
                    .items_center()
                    .overflow_y_scrollbar()
                    .child(self.render_sidebar_buttons(cx)),
            )
            .child(settings)
            .into_any_element()
    }

    #[inline(never)]
    fn render_sidebar_buttons(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = self.sidebar_view;
        let git_enabled = self.settings_ui.config.git_enabled;
        let embedded_enabled = self.settings_ui.config.embedded_module_enabled;
        let cmake_badge = self.cmake_project.toolbar_badge_label();
        let cmake_tooltip = if cmake_badge.is_empty() {
            pinara_core::tr!("workbench.window.tooltip_cmake_build").to_string()
        } else {
            pinara_core::tr!(
                "workbench.window.tooltip_cmake_build_badge",
                badge = cmake_badge
            )
        };
        v_flex()
            .flex_shrink_0()
            .items_center()
            .p(px(3.))
            .gap_1()
            .rounded(px(8.))
            .bg(cx.theme().muted)
            .child(
                Button::new("show-files")
                    .ghost()
                    .with_size(px(ui::ICON_BTN_HEADER))
                    .icon(PinaraIcon::Files)
                    .when(view == SidebarView::Files, |b| b.bg(cx.theme().background))
                    .tooltip(pinara_core::tr!("workbench.window.tooltip_files"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        commands::Command::FilesView.run(this, window, cx);
                    })),
            )
            .child(
                Button::new("btn-sidebar-search")
                    .ghost()
                    .with_size(px(ui::ICON_BTN_HEADER))
                    .icon(PinaraIcon::Search)
                    .when(view == SidebarView::Search, |b| b.bg(cx.theme().background))
                    .tooltip(pinara_core::tr!("workbench.window.tooltip_search"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        commands::Command::SearchFiles.run(this, window, cx);
                    })),
            )
            .child(
                Button::new("btn-sidebar-code-graph")
                    .ghost()
                    .with_size(px(ui::ICON_BTN_HEADER))
                    .icon(PinaraIcon::CodeGraph)
                    .tooltip(pinara_core::tr!("code_graph.open_project"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.on_open_code_graph(&OpenCodeGraph, window, cx);
                    })),
            )
            .when(self.has_suspended_graph(), |bar| {
                bar.child(
                    Button::new("btn-return-code-graph")
                        .ghost()
                        .with_size(px(ui::ICON_BTN_HEADER))
                        .icon(PinaraIcon::Undo)
                        .tooltip(pinara_core::tr!("code_graph.return"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.return_to_code_graph(window, cx);
                        })),
                )
            })
            .child(
                Button::new("btn-sidebar-ssh")
                    .ghost()
                    .with_size(px(ui::ICON_BTN_HEADER))
                    .icon(PinaraIcon::Terminal)
                    .when(view == SidebarView::Ssh, |b| b.bg(cx.theme().background))
                    .tooltip(pinara_core::tr!("workbench.window.ssh_title"))
                    .on_click(cx.listener(|this, _, window, cx| this.show_ssh(window, cx))),
            )
            .when(git_enabled, |bar| {
                let has_git_changes = self
                    .git_panel
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.total_change_count() > 0);
                let dot_color = cx.theme().primary;
                let ring_color = if view == SidebarView::Git {
                    cx.theme().background
                } else {
                    cx.theme().muted
                };
                bar.child(
                    div()
                        .relative()
                        .child(
                            Button::new("btn-sidebar-git")
                                .ghost()
                                .with_size(px(ui::ICON_BTN_HEADER))
                                .icon(PinaraIcon::GitBranch)
                                .when(view == SidebarView::Git, |b| b.bg(cx.theme().background))
                                .tooltip(pinara_core::tr!("workbench.window.tooltip_git_scm"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_git_sidebar(window, cx);
                                })),
                        )
                        .when(has_git_changes, |wrap| {
                            wrap.child(
                                div()
                                    .absolute()
                                    .top(px(3.))
                                    .right(px(3.))
                                    .size(px(6.))
                                    .rounded(px(999.))
                                    .bg(dot_color)
                                    .border_1()
                                    .border_color(ring_color),
                            )
                        }),
                )
            })
            .when(embedded_enabled, |bar| {
                bar.child(
                    Button::new("btn-sidebar-cmake")
                        .ghost()
                        .with_size(px(ui::ICON_BTN_HEADER))
                        .icon(PinaraIcon::FileCmake)
                        .when(view == SidebarView::Cmake, |b| b.bg(cx.theme().background))
                        .tooltip(cmake_tooltip)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_cmake_project_panel(window, cx);
                        })),
                )
            })
            .into_any_element()
    }

    #[inline(never)]
    fn render_title_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = self.active_tab();
        let has_active_tab = active.is_some();
        let is_active_saving = active.is_some_and(|t| t.is_saving);
        let gutter_preview_enabled = active.is_some_and(|t| t.gutter_preview_enabled);
        let markdown_preview_open = active
            .filter(|tab| {
                !self.git_panel.log.open_in_editor
                    && tab.editor.language_id() == "markdown"
                    && tab.disk_snapshot.is_none()
            })
            .map(|tab| tab.markdown_preview.is_some());
        let has_dirty_tabs = self.tab_strip.has_dirty_tabs();
        let is_running = matches!(self.process_state, ProcessUiState::Running { .. });
        let is_building =
            self.build_panel.running || self.build_panel.pending_build_after_save.is_some();
        let can_build = self.can_trigger_active_build() && !is_building;
        let view_menu = cx.entity();

        let more = Button::new("btn-toolbar-more")
            .ghost()
            .with_size(px(ui::ICON_BTN_HEADER))
            .icon(PinaraIcon::More)
            .tooltip(pinara_core::tr!("workbench.window.tooltip_more_actions"))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _window, _cx| {
                let v_open_proj = view_menu.clone();
                let v_ssh = view_menu.clone();
                let v_gutter = view_menu.clone();
                let v_demo = view_menu.clone();
                let v_cancel = view_menu.clone();
                let v_flash_panel = view_menu.clone();
                let v_debug_panel = view_menu.clone();
                menu.item(commands::Command::Palette.menu_item())
                    .item(commands::Command::QuickOpen.menu_item())
                    .item(
                        commands::Command::Symbols
                            .menu_item()
                            .disabled(!has_active_tab),
                    )
                    .item(commands::Command::Shortcuts.menu_item())
                    .separator()
                    .item(
                        PopupMenuItem::new(pinara_core::tr!("workbench.window.menu_new_untitled"))
                            .action(Box::new(NewUntitledFile)),
                    )
                    .item(
                        PopupMenuItem::new(pinara_core::tr!("workbench.window.open_folder"))
                            .action(Box::new(OpenFolder)),
                    )
                    .item(
                        PopupMenuItem::new(pinara_core::tr!("workbench.window.ssh_title"))
                            .on_click(move |_, window, cx| {
                                v_ssh.update(cx, |this, cx| this.show_ssh(window, cx));
                            }),
                    )
                    .item(
                        PopupMenuItem::new(pinara_core::tr!(
                            "workbench.window.menu_open_project_file"
                        ))
                        .on_click(move |_, window, cx| {
                            v_open_proj.update(cx, |this, cx| {
                                this.prompt_open_project_file(window, cx);
                            });
                        }),
                    )
                    .item(
                        PopupMenuItem::new(pinara_core::tr!("workbench.window.menu_open_file"))
                            .action(Box::new(OpenFile)),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new(pinara_core::tr!("workbench.window.menu_save"))
                            .disabled(!has_active_tab || is_active_saving)
                            .action(Box::new(SaveFile)),
                    )
                    .item(
                        PopupMenuItem::new(pinara_core::tr!(
                            "workbench.window.menu_save_as_ellipsis"
                        ))
                        .disabled(!has_active_tab || is_active_saving)
                        .action(Box::new(SaveAs)),
                    )
                    .item(
                        PopupMenuItem::new(pinara_core::tr!("workbench.window.menu_save_all"))
                            .disabled(!has_dirty_tabs)
                            .action(Box::new(SaveAllFiles)),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new(pinara_core::tr!(
                            "workbench.window.menu_format_document"
                        ))
                        .disabled(!has_active_tab)
                        .action(Box::new(FormatDocument)),
                    )
                    .item(
                        PopupMenuItem::new(pinara_core::tr!("workbench.window.menu_find_in_file"))
                            .disabled(!has_active_tab)
                            .action(Box::new(FindInEditor)),
                    )
                    .item(
                        PopupMenuItem::new(pinara_core::tr!("workbench.window.menu_go_to_line"))
                            .disabled(!has_active_tab)
                            .action(Box::new(GoToLine)),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new(pinara_core::tr!("workbench.window.menu_build"))
                            .disabled(!can_build)
                            .action(Box::new(BuildProject)),
                    )
                    .item(
                        PopupMenuItem::new(pinara_core::tr!("workbench.workflow.btn_flash_run"))
                            .disabled(!can_build)
                            .action(Box::new(FlashAndRunProject)),
                    )
                    .item(
                        PopupMenuItem::new(pinara_core::tr!("workbench.workflow.btn_debug_main"))
                            .disabled(!can_build)
                            .action(Box::new(DebugProject)),
                    )
                    .item(
                        PopupMenuItem::new(pinara_core::tr!("workbench.window.menu_stop_build"))
                            .disabled(!is_building)
                            .action(Box::new(CancelBuild)),
                    )
                    .item(
                        PopupMenuItem::new(pinara_core::tr!(
                            "workbench.workflow.menu_open_flash_panel"
                        ))
                        .on_click(move |_, _window, cx| {
                            v_flash_panel.update(cx, |this, cx| {
                                this.open_results_tab(ResultsTab::Flash, cx);
                            });
                        }),
                    )
                    .item(
                        PopupMenuItem::new(pinara_core::tr!(
                            "workbench.workflow.menu_open_debug_panel"
                        ))
                        .on_click(move |_, _window, cx| {
                            v_debug_panel.update(cx, |this, cx| {
                                this.open_results_tab(ResultsTab::Debug, cx);
                            });
                        }),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new(if gutter_preview_enabled {
                            pinara_core::tr!("workbench.window.menu_clear_line_marker")
                        } else {
                            pinara_core::tr!("workbench.window.menu_mark_current_line")
                        })
                        .disabled(!has_active_tab)
                        .on_click(move |_, _window, cx| {
                            v_gutter.update(cx, |this, cx| this.toggle_gutter_preview(cx));
                        }),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new(pinara_core::tr!(
                            "workbench.window.menu_cancellable_demo"
                        ))
                        .on_click(move |_, window, cx| {
                            v_demo.update(cx, |this, cx| {
                                this.on_run_cancellable_demo(&RunCancellableDemo, window, cx);
                            });
                        }),
                    )
                    .item(
                        PopupMenuItem::new(pinara_core::tr!(
                            "workbench.window.menu_cancel_process"
                        ))
                        .disabled(!is_running)
                        .on_click(move |_, window, cx| {
                            v_cancel.update(cx, |this, cx| {
                                this.on_cancel_task(&CancelRunningTask, window, cx);
                            });
                        }),
                    )
            });
        let tabs = self.render_file_tabs(cx);
        TitleBar::new()
            .window_controls(!cfg!(windows))
            .overflow_hidden()
            .h(px(TITLEBAR_HEIGHT_PX))
            .pl(px(TITLEBAR_LEFT_PAD_PX))
            .border_b_0()
            .bg(cx.theme().transparent)
            .child(
                h_flex()
                    .min_w_0()
                    .flex_1()
                    .overflow_hidden()
                    .child(div().min_w_0().max_w_full().overflow_hidden().child(tabs))
                    .child(
                        // Keep the Windows caption drag hitbox behind the button out of the click.
                        Button::new("btn-new-tab")
                            .ghost()
                            .with_size(px(ui::ICON_BTN_HEADER))
                            .icon(PinaraIcon::Plus)
                            .tooltip(pinara_core::tr!("workbench.window.new_tab_shortcut"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.new_untitled_tab(window, cx);
                            }))
                            .occlude(),
                    ),
            )
            .when_some(markdown_preview_open, |bar, open| {
                bar.child(
                    div().flex_shrink_0().occlude().child(
                        Button::new("crumb-markdown-preview")
                            .ghost()
                            .with_size(px(ui::ICON_BTN_HEADER))
                            .icon(if open {
                                PinaraIcon::EyeOff
                            } else {
                                PinaraIcon::Eye
                            })
                            .tooltip(pinara_core::tr!(
                                "workbench.window.tooltip_toggle_markdown_preview"
                            ))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_markdown_preview(cx);
                            })),
                    ),
                )
            })
            .child(self.render_toolbar_workflow_controls(cx))
            .child(
                div().flex_shrink_0().occlude().child(
                    Button::new("btn-toolbar-serial")
                        .ghost()
                        .with_size(px(ui::ICON_BTN_HEADER))
                        .icon(PinaraIcon::Serial)
                        .tooltip(pinara_core::tr!("workbench.window.tooltip_serial_monitor"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open_serial_panel(cx);
                        })),
                ),
            )
            .child(div().flex_shrink_0().occlude().child(more))
            .into_any_element()
    }

    #[inline(never)]
    fn render_document_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let banner = self.document_banner.as_ref()?.clone();

        let (message, actions_row): (String, AnyElement) = match banner {
            DocumentBanner::DecodeFailed {
                path,
                reload_target,
                error_message,
            } => {
                let p_gbk = path.clone();
                let p_gb18030 = path.clone();
                let p_u16le = path.clone();
                let p_u16be = path.clone();
                let buttons = ui::banner_actions(|row| {
                    row.child(
                        Button::new("decode-gbk")
                            .primary()
                            .xsmall()
                            .label(pinara_core::tr!("workbench.window.btn_open_gbk"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_or_reload_path(
                                    p_gbk.clone(),
                                    reload_target,
                                    Some(TextEncoding::Gbk),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("decode-gb18030")
                            .ghost()
                            .xsmall()
                            .label(pinara_core::tr!("workbench.window.btn_open_gb18030"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_or_reload_path(
                                    p_gb18030.clone(),
                                    reload_target,
                                    Some(TextEncoding::Gb18030),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("decode-u16le")
                            .ghost()
                            .xsmall()
                            .label("UTF-16 LE")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_or_reload_path(
                                    p_u16le.clone(),
                                    reload_target,
                                    Some(TextEncoding::Utf16Le { bom: false }),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("decode-u16be")
                            .ghost()
                            .xsmall()
                            .label("UTF-16 BE")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_or_reload_path(
                                    p_u16be.clone(),
                                    reload_target,
                                    Some(TextEncoding::Utf16Be { bom: false }),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("decode-cancel")
                            .ghost()
                            .xsmall()
                            .label(pinara_core::tr!("workbench.window.btn_cancel"))
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.dismiss_document_banner(cx);
                            })),
                    )
                });
                (
                    pinara_core::tr!("workbench.window.banner_decode_failed", err = error_message),
                    buttons,
                )
            }
            DocumentBanner::LossyEncoding {
                doc_id,
                target_path,
                encoding,
                offending_char,
                line,
                column,
                close_after_save,
            } => {
                let target_for_save = target_path.clone();
                let buttons = ui::banner_actions(|row| {
                    row.child(
                        Button::new("lossy-convert-utf8-save")
                            .primary()
                            .xsmall()
                            .label(pinara_core::tr!("workbench.window.btn_convert_utf8_save"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.document_banner = None;
                                if let Some((tp, condition)) = target_for_save.clone() {
                                    this.save_document_as_checked(
                                        doc_id,
                                        SaveAsOptions {
                                            target_path: tp,
                                            encoding: Some(TextEncoding::Utf8 { bom: false }),
                                            line_ending: None,
                                            close_after_save,
                                        },
                                        Some(condition),
                                        window,
                                        cx,
                                    );
                                } else {
                                    this.convert_tab_encoding(
                                        doc_id,
                                        TextEncoding::Utf8 { bom: false },
                                        cx,
                                    );
                                    this.save_document(doc_id, close_after_save, window, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("lossy-save-as-utf8")
                            .ghost()
                            .xsmall()
                            .label(pinara_core::tr!("workbench.window.btn_save_as_utf8"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.document_banner = None;
                                this.prompt_save_as_for_tab(
                                    doc_id,
                                    Some(TextEncoding::Utf8 { bom: false }),
                                    close_after_save,
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("lossy-cancel")
                            .ghost()
                            .xsmall()
                            .label(pinara_core::tr!("workbench.window.btn_cancel"))
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.dismiss_document_banner(cx);
                            })),
                    )
                });
                (
                    pinara_core::tr!(
                        "workbench.window.banner_lossy_encoding",
                        ch = offending_char,
                        line = line,
                        col = column,
                        encoding = encoding.label()
                    ),
                    buttons,
                )
            }
            DocumentBanner::MixedLineEnding {
                doc_id,
                target_path,
                target_encoding,
                close_after_save,
            } => {
                let tp_crlf = target_path.clone();
                let tp_lf = target_path.clone();
                let buttons = ui::banner_actions(|row| {
                    row.child(
                        Button::new("mixed-crlf-save")
                            .primary()
                            .xsmall()
                            .label(pinara_core::tr!("workbench.window.btn_normalize_crlf_save"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.document_banner = None;
                                if let Some((tp, condition)) = tp_crlf.clone() {
                                    this.save_document_as_checked(
                                        doc_id,
                                        SaveAsOptions {
                                            target_path: tp,
                                            encoding: Some(target_encoding),
                                            line_ending: Some(LineEnding::CrLf),
                                            close_after_save,
                                        },
                                        Some(condition),
                                        window,
                                        cx,
                                    );
                                } else {
                                    this.set_tab_line_ending(doc_id, LineEnding::CrLf, cx);
                                    this.save_document(doc_id, close_after_save, window, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("mixed-lf-save")
                            .ghost()
                            .xsmall()
                            .label(pinara_core::tr!("workbench.window.btn_normalize_lf_save"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.document_banner = None;
                                if let Some((tp, condition)) = tp_lf.clone() {
                                    this.save_document_as_checked(
                                        doc_id,
                                        SaveAsOptions {
                                            target_path: tp,
                                            encoding: Some(target_encoding),
                                            line_ending: Some(LineEnding::Lf),
                                            close_after_save,
                                        },
                                        Some(condition),
                                        window,
                                        cx,
                                    );
                                } else {
                                    this.set_tab_line_ending(doc_id, LineEnding::Lf, cx);
                                    this.save_document(doc_id, close_after_save, window, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("mixed-cancel")
                            .ghost()
                            .xsmall()
                            .label(pinara_core::tr!("workbench.window.btn_cancel"))
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.dismiss_document_banner(cx);
                            })),
                    )
                });
                (
                    pinara_core::tr!("workbench.window.banner_mixed_eol").to_string(),
                    buttons,
                )
            }
            DocumentBanner::ExternalConflict {
                doc_id,
                path,
                close_after_save,
            } => {
                let reload_path = path.clone();
                let buttons = ui::banner_actions(|row| {
                    row.child(
                        Button::new("conflict-diff")
                            .ghost()
                            .xsmall()
                            .label(pinara_core::tr!("workbench.window.btn_compare_diff"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.compare_tab_with_disk(doc_id, window, cx);
                            })),
                    )
                    .child(
                        Button::new("conflict-reload")
                            .primary()
                            .xsmall()
                            .label(pinara_core::tr!("workbench.window.btn_reload_disk"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let enc = this.tabs.get(&doc_id).map(|t| t.meta.encoding);
                                this.document_banner = None;
                                this.open_or_reload_path(
                                    reload_path.clone(),
                                    Some(doc_id),
                                    enc,
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("conflict-save-as")
                            .ghost()
                            .xsmall()
                            .label(pinara_core::tr!("workbench.window.menu_save_as_dots"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.document_banner = None;
                                this.prompt_save_as_for_tab(
                                    doc_id,
                                    None,
                                    close_after_save,
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("conflict-force-overwrite")
                            .danger()
                            .xsmall()
                            .label(pinara_core::tr!("workbench.window.btn_force_overwrite"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.save_document_force_overwrite(
                                    doc_id,
                                    close_after_save,
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("conflict-cancel")
                            .ghost()
                            .xsmall()
                            .label(pinara_core::tr!("workbench.window.btn_cancel"))
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.dismiss_document_banner(cx);
                            })),
                    )
                });
                (
                    pinara_core::tr!(
                        "workbench.window.banner_external_conflict",
                        path = path.display()
                    ),
                    buttons,
                )
            }
            DocumentBanner::DirtyReopenEncoding {
                doc_id,
                path,
                encoding,
            } => {
                let buttons = ui::banner_actions(|row| {
                    row.child(
                        Button::new("reopen-discard-confirm")
                            .danger()
                            .xsmall()
                            .label(pinara_core::tr!(
                                "workbench.window.btn_discard_and_reload_encoding",
                                encoding = encoding.label()
                            ))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.reopen_tab_with_encoding(doc_id, encoding, true, window, cx);
                            })),
                    )
                    .child(
                        Button::new("reopen-discard-cancel")
                            .ghost()
                            .xsmall()
                            .label(pinara_core::tr!("workbench.window.btn_cancel"))
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.dismiss_document_banner(cx);
                            })),
                    )
                });
                (
                    pinara_core::tr!(
                        "workbench.window.banner_dirty_reopen_encoding",
                        path = path.display(),
                        encoding = encoding.label()
                    ),
                    buttons,
                )
            }
            DocumentBanner::ExternalModified {
                doc_id,
                path,
                diff_headline,
            } => {
                let buttons = self.render_external_modified_actions(doc_id, path.clone(), cx);
                let message = if let Some(detail) = diff_headline {
                    pinara_core::tr!(
                        "workbench.window.banner_external_modified_detail",
                        path = path.display(),
                        detail = detail
                    )
                } else {
                    pinara_core::tr!(
                        "workbench.window.banner_external_modified",
                        path = path.display()
                    )
                };
                (message, buttons)
            }
            DocumentBanner::ExternalDeleted { doc_id, path } => {
                let buttons = self.render_external_deleted_actions(doc_id, cx);
                (
                    pinara_core::tr!(
                        "workbench.window.banner_external_deleted",
                        path = path.display()
                    ),
                    buttons,
                )
            }
        };

        Some(ui::banner(
            BannerTone::Warning,
            PinaraIcon::Warning,
            message,
            actions_row,
            cx,
        ))
    }

    #[inline(never)]
    fn render_external_modified_actions(
        &self,
        doc_id: DocumentId,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .gap_1()
            .flex_wrap()
            .child(
                Button::new("ext-mod-diff")
                    .ghost()
                    .xsmall()
                    .label(pinara_core::tr!("workbench.window.btn_compare_diff"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.compare_tab_with_disk(doc_id, window, cx);
                    })),
            )
            .child(
                Button::new("ext-mod-reload")
                    .primary()
                    .xsmall()
                    .label(pinara_core::tr!("workbench.window.btn_reload_disk"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let enc = this.tabs.get(&doc_id).map(|t| t.meta.encoding);
                        this.document_banner = None;
                        this.open_or_reload_path(path.clone(), Some(doc_id), enc, window, cx);
                    })),
            )
            .child(
                Button::new("ext-mod-save-as")
                    .ghost()
                    .xsmall()
                    .label(pinara_core::tr!("workbench.window.menu_save_as_dots"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.document_banner = None;
                        this.prompt_save_as_for_tab(doc_id, None, false, window, cx);
                    })),
            )
            .child(
                Button::new("ext-mod-force-save")
                    .danger()
                    .xsmall()
                    .label(pinara_core::tr!("workbench.window.btn_force_overwrite"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.save_document_force_overwrite(doc_id, false, window, cx);
                    })),
            )
            .child(
                Button::new("ext-mod-dismiss")
                    .ghost()
                    .xsmall()
                    .label(pinara_core::tr!("workbench.window.btn_ignore"))
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.dismiss_document_banner(cx);
                    })),
            )
            .into_any_element()
    }

    #[inline(never)]
    fn render_external_deleted_actions(
        &self,
        doc_id: DocumentId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .gap_1()
            .flex_wrap()
            .child(
                Button::new("ext-del-resave")
                    .primary()
                    .xsmall()
                    .label(pinara_core::tr!(
                        "workbench.window.btn_resave_original_path"
                    ))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.save_document_force_overwrite(doc_id, false, window, cx);
                    })),
            )
            .child(
                Button::new("ext-del-save-as")
                    .ghost()
                    .xsmall()
                    .label(pinara_core::tr!("workbench.window.menu_save_as_dots"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.document_banner = None;
                        this.prompt_save_as_for_tab(doc_id, None, false, window, cx);
                    })),
            )
            .child(
                Button::new("ext-del-close")
                    .danger()
                    .xsmall()
                    .label(pinara_core::tr!("workbench.window.menu_close_tab"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.document_banner = None;
                        this.request_close_tab(doc_id, window, cx);
                    })),
            )
            .child(
                Button::new("ext-del-dismiss")
                    .ghost()
                    .xsmall()
                    .label(pinara_core::tr!("workbench.window.btn_ignore"))
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.dismiss_document_banner(cx);
                    })),
            )
            .into_any_element()
    }

    #[inline(never)]
    fn render_pending_close_action(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        match self.pending_close.as_ref()? {
            PendingCloseAction::Close(pending) => Some(
                self.render_pending_close_banner(
                    pending
                        .dirty_names
                        .join(pinara_core::tr!("workbench.window.list_separator")),
                    pending.close_window_after,
                    cx,
                ),
            ),
            PendingCloseAction::Delete { path, .. } => {
                let mut dirty_names: Vec<String> = self
                    .tabs
                    .values()
                    .filter(|tab| {
                        !tab.meta.is_untitled
                            && tree_relative_path(&tab.meta.path, path).is_some()
                            && (tab.meta.is_dirty() || tab.editor.is_composing(cx))
                    })
                    .map(|tab| tab.meta.path.display().to_string())
                    .collect();
                dirty_names.sort();
                let mut prompt = pinara_core::tr!(
                    "workbench.window.banner_delete_confirm",
                    path = path.display()
                );
                if !dirty_names.is_empty() {
                    let files =
                        dirty_names.join(pinara_core::tr!("workbench.window.list_separator"));
                    prompt.push_str(&pinara_core::tr!(
                        "workbench.window.banner_delete_unsaved_suffix",
                        files = files
                    ));
                }
                let actions = h_flex()
                    .gap_2()
                    .child(
                        Button::new("confirm-tree-delete")
                            .danger()
                            .xsmall()
                            .label(pinara_core::tr!("workbench.window.btn_delete_keep_buffers"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm_delete_tree_entry(window, cx);
                            })),
                    )
                    .child(
                        Button::new("cancel-tree-delete")
                            .ghost()
                            .xsmall()
                            .label(pinara_core::tr!("workbench.window.btn_cancel"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.cancel_pending_close(cx);
                            })),
                    );
                Some(ui::banner(
                    BannerTone::Danger,
                    PinaraIcon::Warning,
                    prompt,
                    actions,
                    cx,
                ))
            }
        }
    }

    #[inline(never)]
    fn render_pending_close_banner(
        &self,
        dirty_list: String,
        close_window_after: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let prompt_text = if close_window_after {
            pinara_core::tr!(
                "workbench.window.banner_close_window_confirm",
                files = dirty_list
            )
        } else {
            pinara_core::tr!(
                "workbench.window.banner_close_tabs_confirm",
                files = dirty_list
            )
        };
        let save_label = if close_window_after {
            pinara_core::tr!("workbench.window.btn_save_and_exit")
        } else {
            pinara_core::tr!("workbench.window.btn_save_and_close")
        };
        let discard_label = if close_window_after {
            pinara_core::tr!("workbench.window.btn_discard_and_exit")
        } else {
            pinara_core::tr!("workbench.window.btn_discard_and_close")
        };

        let actions = h_flex()
            .gap_2()
            .child(
                Button::new("confirm-save-close")
                    .primary()
                    .xsmall()
                    .label(save_label)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.confirm_save_and_close_pending(window, cx);
                    })),
            )
            .when(
                close_window_after && self.settings_ui.config.offer_exit_drafts,
                |actions| {
                    actions.child(
                        Button::new("keep-drafts-exit")
                            .xsmall()
                            .label(pinara_core::tr!("workbench.commands.keep_drafts_and_exit"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.keep_drafts_and_close(window, cx);
                            })),
                    )
                },
            )
            .child(
                Button::new("confirm-discard-close")
                    .danger()
                    .xsmall()
                    .label(discard_label)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.confirm_discard_and_close_pending(window, cx);
                    })),
            )
            .child(
                Button::new("confirm-cancel-close")
                    .ghost()
                    .xsmall()
                    .label(pinara_core::tr!("workbench.window.btn_cancel"))
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.cancel_pending_close(cx);
                    })),
            );
        ui::banner(
            BannerTone::Danger,
            PinaraIcon::Warning,
            prompt_text,
            actions,
            cx,
        )
    }

    #[inline(never)]
    fn render_sidebar_slot(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Pixels, Option<AnyElement>) {
        let viewport_w = window.viewport_size().width;
        let open_w = if viewport_w > px(0.) {
            let reserve = if self.debug_inspection_open() {
                MIN_INSPECTION_WIDTH + INSPECTION_GAP + 280. + 6.
            } else {
                260.
            };
            self.sidebar_width
                .min((viewport_w - px(ACTIVITY_BAR_WIDTH_PX + reserve)).max(px(MIN_SIDEBAR_WIDTH)))
        } else {
            self.sidebar_width
        };
        let Some(animated_w) = motion::sample_sidebar_width(
            "workbench-sidebar-width",
            self.sidebar_visible,
            open_w,
            self.dragging_sidebar,
            window,
            cx,
        ) else {
            return (px(0.), None);
        };
        let w_f32 = f32::from(animated_w);
        let seam_t = sidebar_seam_progress(animated_w);
        let gap = px(SIDEBAR_CARD_GAP_PX * seam_t);
        let card_w = (animated_w - gap).max(px(0.));
        let inner_radius = px(SIDEBAR_CARD_RADIUS_PX * seam_t);
        let content_w = (open_w - px(SIDEBAR_CARD_GAP_PX)).max(px(0.));
        let fade_span = (f32::from(open_w) - SIDEBAR_SEAM_FUSED_PX).max(1.0);
        let content_fade = ((w_f32 - SIDEBAR_SEAM_FUSED_PX) / fade_span).clamp(0.0, 1.0);
        let fused_card_opacity = if seam_t > 0.0 {
            1.0
        } else {
            (w_f32 / SIDEBAR_SEAM_FUSED_PX).clamp(0.0, 1.0)
        };
        let sidebar_view = self.render_sidebar(window, cx);
        let view = cx.entity();

        let slot = div()
            .id("workbench-sidebar-slot")
            .flex_none()
            .h_full()
            .w(animated_w)
            .overflow_hidden()
            .relative()
            .child(
                div()
                    .w(card_w)
                    .h_full()
                    .overflow_hidden()
                    .rounded_tl(px(SIDEBAR_CARD_RADIUS_PX))
                    .rounded_bl(px(SIDEBAR_CARD_RADIUS_PX))
                    .rounded_tr(inner_radius)
                    .rounded_br(inner_radius)
                    .bg(cx.theme().background)
                    .opacity(fused_card_opacity)
                    .child(
                        div()
                            .w(content_w)
                            .h_full()
                            .opacity(content_fade)
                            .child(sidebar_view),
                    ),
            )
            .when(self.sidebar_visible, |slot| {
                let view_drag = view.clone();
                let view_dbl = view.clone();
                slot.child(
                    resize_handle("sidebar-resize-handle", Axis::Horizontal)
                        .inside(HandleEdge::Trailing)
                        .on_drag(SidebarResizeDrag, move |drag, _, _, cx| {
                            cx.stop_propagation();
                            view_drag.update(cx, |this, _| {
                                this.dragging_sidebar = true;
                            });
                            cx.new(|_| drag.clone())
                        })
                        .on_double_click(move |_, _, cx| {
                            view_dbl.update(cx, |this, cx| {
                                this.dragging_sidebar = false;
                                this.sidebar_width = px(DEFAULT_SIDEBAR_WIDTH);
                                cx.notify();
                            });
                        }),
                )
            })
            .into_any_element();

        (animated_w, Some(slot))
    }

    #[inline(never)]
    fn render_inspection_slot(
        &self,
        left: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Pixels, Option<AnyElement>) {
        let open = self.debug_inspection_open();
        let available = window.viewport_size().width - px(ACTIVITY_BAR_WIDTH_PX + 6.) - left;
        let width = inspection_width_for(self.inspection_width, available);
        let Some(extent) = motion::sample_sidebar_width(
            "workbench-inspection-width",
            open,
            width + px(INSPECTION_GAP),
            self.dragging_inspection || self.dragging_sidebar,
            window,
            cx,
        ) else {
            return (px(0.), None);
        };
        // Clip a full-width panel during motion so register columns stay put.
        let extent = extent.min(available.max(px(0.)));
        let header_width = (extent - px(INSPECTION_GAP) - caption_width()).clamp(px(0.), width);
        let view_drag = cx.entity();
        let view_reset = cx.entity();
        let slot = div()
            .id("workbench-inspection-slot")
            .test_support()
            .relative()
            .flex_none()
            .w(extent)
            .h_full()
            .overflow_hidden()
            .child(self.render_debug_inspection(width, header_width, window, cx))
            .when(!open, |slot| {
                slot.child(div().absolute().inset_0().occlude())
            })
            .when(open, |slot| {
                slot.child(
                    resize_handle("inspection-resize-handle", Axis::Horizontal)
                        .inside(HandleEdge::Leading)
                        .on_drag(InspectionResizeDrag, move |drag, _, _, cx| {
                            cx.stop_propagation();
                            view_drag.update(cx, |this, _| this.dragging_inspection = true);
                            cx.new(|_| drag.clone())
                        })
                        .on_double_click(move |_, _, cx| {
                            view_reset.update(cx, |this, cx| {
                                this.dragging_inspection = false;
                                this.inspection_width = px(DEFAULT_INSPECTION_WIDTH);
                                cx.notify();
                            });
                        }),
                )
            })
            .into_any_element();
        (extent, Some(slot))
    }

    #[inline(never)]
    fn render_editor_card_shell(
        &self,
        sidebar_occupied_w: Pixels,
        title_bar: AnyElement,
        main_view: AnyElement,
        cx: &App,
    ) -> AnyElement {
        let body = v_flex()
            .size_full()
            .child(title_bar)
            .child(div().flex_1().min_h_0().child(main_view));

        if sidebar_occupied_w <= px(0.) {
            return div()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(ui::card(body, cx))
                .into_any_element();
        }

        let seam_t = sidebar_seam_progress(sidebar_occupied_w);
        if seam_t > 0.0 {
            let inner_radius = px(SIDEBAR_CARD_RADIUS_PX * seam_t);
            return div()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(
                    div()
                        .size_full()
                        .overflow_hidden()
                        .rounded_tr(px(SIDEBAR_CARD_RADIUS_PX))
                        .rounded_br(px(SIDEBAR_CARD_RADIUS_PX))
                        .rounded_tl(inner_radius)
                        .rounded_bl(inner_radius)
                        .bg(cx.theme().background)
                        .child(body),
                )
                .into_any_element();
        }

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .relative()
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right_0()
                    .left(-sidebar_occupied_w)
                    .rounded(px(SIDEBAR_CARD_RADIUS_PX))
                    .bg(cx.theme().background),
            )
            .child(div().size_full().overflow_hidden().child(body))
            .into_any_element()
    }

    #[inline(never)]
    fn render_bottom_panel_slot(
        &self,
        results_occupied_h: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let viewport_h = window.viewport_size().height;
        let open_h = if viewport_h > px(0.) {
            let available =
                (viewport_h - results_occupied_h - px(180.)).max(px(MIN_BOTTOM_PANEL_HEIGHT));
            self.bottom_panel_height.min(available)
        } else {
            self.bottom_panel_height
        };
        let animated_h = motion::sample_panel_extent(
            "workbench-bottom-panel-height",
            self.is_terminal_panel_visible(),
            open_h,
            self.dragging_bottom_panel,
            window,
            cx,
        );
        if !self.is_terminal_panel_visible() && animated_h <= px(motion::PANEL_UNMOUNT_PX) {
            return None;
        }
        let ratio = if open_h > px(0.) {
            (animated_h / open_h).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let fade = (0.2 + 0.8 * ratio).clamp(0.0, 1.0);
        let bottom_view = render_terminal_panel_body(self, window, cx);
        let view = cx.entity();

        Some(
            div()
                .id("workbench-bottom-slot")
                .flex_none()
                .w_full()
                .h(animated_h)
                .overflow_hidden()
                .relative()
                .child(
                    div()
                        .w_full()
                        .h(open_h)
                        .pt(px(6.))
                        .opacity(fade)
                        .child(ui::card(bottom_view, cx)),
                )
                .when(self.is_terminal_panel_visible(), |slot| {
                    let view_drag = view.clone();
                    let view_dbl = view.clone();
                    slot.child(
                        resize_handle("bottom-panel-resize-handle", Axis::Vertical)
                            .inside(HandleEdge::Leading)
                            .on_drag(BottomPanelResizeDrag, move |drag, _, _, cx| {
                                cx.stop_propagation();
                                view_drag.update(cx, |this, _| {
                                    this.dragging_bottom_panel = true;
                                });
                                cx.new(|_| drag.clone())
                            })
                            .on_double_click(move |_, _, cx| {
                                view_dbl.update(cx, |this, cx| {
                                    this.dragging_bottom_panel = false;
                                    this.bottom_panel_height = px(DEFAULT_BOTTOM_PANEL_HEIGHT);
                                    cx.notify();
                                });
                            }),
                    )
                })
                .into_any_element(),
        )
    }

    #[inline(never)]
    fn render_results_panel_slot(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Pixels, Option<AnyElement>) {
        let dock_open = self.results_tab.is_some();
        let viewport_h = window.viewport_size().height;
        let open_h = if viewport_h > px(0.) {
            self.results_panel_height
                .min((viewport_h - px(180.)).max(px(MIN_RESULTS_PANEL_HEIGHT)))
        } else {
            self.results_panel_height
        };
        let animated_h = motion::sample_panel_extent(
            "workbench-results-panel-height",
            dock_open,
            open_h,
            self.dragging_results_panel,
            window,
            cx,
        );
        if !dock_open && animated_h <= px(motion::PANEL_UNMOUNT_PX) {
            return (px(0.), None);
        }
        let ratio = if open_h > px(0.) {
            (animated_h / open_h).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let fade = (0.2 + 0.8 * ratio).clamp(0.0, 1.0);
        let results_view = self
            .results_tab
            .map(|tab| render_results_panel(self, tab, window, cx));
        let view = cx.entity();

        let slot = div()
            .id("workbench-results-slot")
            .flex_none()
            .w_full()
            .h(animated_h)
            .overflow_hidden()
            .relative()
            .child(
                div()
                    .w_full()
                    .h(open_h)
                    .pt(px(6.))
                    .opacity(fade)
                    .children(results_view.map(|view| ui::card(view, cx))),
            )
            .when(dock_open, |slot| {
                let view_drag = view.clone();
                let view_dbl = view.clone();
                slot.child(
                    resize_handle("results-panel-resize-handle", Axis::Vertical)
                        .inside(HandleEdge::Leading)
                        .on_drag(ResultsPanelResizeDrag, move |drag, _, _, cx| {
                            cx.stop_propagation();
                            view_drag.update(cx, |this, _| {
                                this.dragging_results_panel = true;
                            });
                            cx.new(|_| drag.clone())
                        })
                        .on_double_click(move |_, _, cx| {
                            view_dbl.update(cx, |this, cx| {
                                this.dragging_results_panel = false;
                                this.results_panel_height = px(DEFAULT_RESULTS_PANEL_HEIGHT);
                                cx.notify();
                            });
                        }),
                )
            })
            .into_any_element();

        (animated_h, Some(slot))
    }

    #[inline(never)]
    fn render_status_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        render_workbench_status_bar(self, cx)
    }

    // -------------------------------------------------------------------------
    // public panel bridges, Outline, Status Bar controls,
    // Find/Replace, Go-to-Line, Tree ops, Formatter, and Git orchestration
    // -------------------------------------------------------------------------

    pub(crate) fn active_tab_id_live(&self) -> Option<DocumentId> {
        self.tab_strip.active_id()
    }

    pub(crate) fn active_tab_ref(&self) -> Option<&OpenTab> {
        self.active_tab()
    }

    pub(crate) fn workspace_tree_ref(&self) -> Option<&WorkspaceTree> {
        self.workspace.as_ref()
    }

    pub(crate) fn workspace_epoch_current(&self) -> WorkspaceEpoch {
        self.workspace_epoch
    }

    pub(crate) fn process_status_text(&self) -> Option<String> {
        match &self.process_state {
            ProcessUiState::Running { label, .. } => Some(pinara_core::tr!(
                "workbench.actions.process_running",
                label = label
            )),
            ProcessUiState::Finished { summary } => Some(summary.clone()),
            ProcessUiState::Idle => None,
        }
    }

    pub(crate) fn sidebar_view_kind(&self) -> SidebarView {
        self.sidebar_view
    }

    pub(crate) fn is_sidebar_visible(&self) -> bool {
        self.sidebar_visible
    }

    pub(crate) fn open_results_tab(&mut self, tab: ResultsTab, cx: &mut Context<Self>) {
        self.results_tab = Some(tab);
        if matches!(tab, ResultsTab::Flash | ResultsTab::Debug)
            && !self.cmake_project.project_config.build.is_esp_idf()
        {
            self.refresh_probes(cx);
        }
        if tab == ResultsTab::Serial {
            self.on_serial_tab_opened(cx);
        }
        cx.notify();
    }

    pub(crate) fn toggle_outline_expanded(&mut self, cx: &mut Context<Self>) {
        self.outline_panel.expanded = !self.outline_panel.expanded;
        if self.outline_panel.expanded {
            self.sync_active_outline(cx);
        }
        cx.notify();
    }

    fn sync_active_outline(&mut self, cx: &App) {
        if !self.sidebar_visible
            || self.sidebar_view != SidebarView::Files
            || !self.settings_ui.config.show_outline
            || !self.outline_panel.expanded
        {
            return;
        }
        let tab = self.tab_strip.active_id().and_then(|id| self.tabs.get(&id));
        self.outline_panel.sync_from_active(tab, cx);
    }

    pub(crate) fn jump_active_editor_to_line(
        &mut self,
        line_1based: u32,
        col_1based: Option<u32>,
        unit: ColumnUnit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.record_navigation(cx);
        let Some(tab) = self.active_tab() else {
            return;
        };
        tab.editor
            .jump_to_line_column(line_1based, col_1based, unit, window, cx);
        let editor_entity = tab.editor.entity().clone();
        window.defer(cx, move |window, cx| {
            editor_entity.update(cx, |state, cx| state.focus(window, cx));
        });
        cx.notify();
    }

    pub(crate) fn set_tab_indentation(
        &mut self,
        doc_id: DocumentId,
        tab_width: u8,
        insert_spaces: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.tabs.get_mut(&doc_id) {
            tab.editor.set_tab_indent(tab_width, insert_spaces, cx);
            let mode = if insert_spaces {
                pinara_core::tr!("workbench.actions.indent_spaces")
            } else {
                pinara_core::tr!("workbench.actions.indent_tabs")
            };
            self.report_success(pinara_core::tr!(
                "workbench.actions.tab_indent_updated",
                mode = mode,
                width = tab_width
            ));
            cx.notify();
        }
    }

    pub(crate) fn set_tab_language(
        &mut self,
        doc_id: DocumentId,
        lang_id: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.tabs.get_mut(&doc_id) {
            tab.editor.set_language_by_id(lang_id, cx);
            let display = tab.editor.language_display();
            self.outline_panel.invalidate();
            self.report_success(pinara_core::tr!(
                "workbench.actions.syntax_highlight_updated",
                display = display
            ));
            cx.notify();
        }
    }

    pub(crate) fn set_tab_language_auto(&mut self, doc_id: DocumentId, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get_mut(&doc_id) {
            if tab.meta.is_untitled {
                tab.editor
                    .set_untitled_language(&self.settings_ui.config.default_new_file_language, cx);
            } else {
                tab.editor.set_language_from_path(Some(&tab.meta.path), cx);
            }
            let display = tab.editor.language_display();
            self.outline_panel.invalidate();
            self.report_success(pinara_core::tr!(
                "workbench.actions.syntax_highlight_auto_updated",
                display = display
            ));
            cx.notify();
        }
    }

    pub(crate) fn collapse_all_tree_dirs(&mut self, cx: &mut Context<Self>) {
        if let Some(ws) = self.workspace.as_mut() {
            ws.collapse_all();
            self.sync_tree_state(cx);
            cx.notify();
        }
    }

    pub(crate) fn reveal_entry_in_explorer(&mut self, target: PathBuf, cx: &mut Context<Self>) {
        if let Err(err) = reveal_in_file_manager(&target) {
            self.report_error(pinara_core::tr!(
                "workbench.actions.reveal_in_explorer_failed",
                err = err
            ));
            cx.notify();
        }
    }

    pub(crate) fn delete_tree_entry(
        &mut self,
        target: PathBuf,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.exit_drafts.cancel();
        self.pending_close = Some(PendingCloseAction::Delete {
            path: target,
            epoch: self.workspace_epoch,
        });
        cx.notify();
    }

    fn confirm_delete_tree_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_start_tree_mutation(cx) {
            return;
        }
        let Some(PendingCloseAction::Delete {
            path: target,
            epoch,
        }) = self.pending_close.take()
        else {
            return;
        };
        if self.workspace_epoch != epoch {
            self.report_warning(
                pinara_core::tr!("workbench.actions.delete_workspace_switched").to_string(),
            );
            cx.notify();
            return;
        }
        let Some(parent) = target.parent().map(Path::to_path_buf) else {
            return;
        };
        self.tree_mutation_paths = vec![target.clone()];
        for tab in self.tabs.values_mut() {
            if !tab.meta.is_untitled && tree_relative_path(&tab.meta.path, &target).is_some() {
                tab.pending_reload = None;
            }
        }
        let target_for_task = target.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.runtime.handle().spawn(async move {
            let res = delete_workspace_entry(target_for_task).await;
            let _ = tx.send(res);
        });
        let io_id = self.alloc_io_task_id();
        let task = cx.spawn_in(window, async move |this, window| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, window, cx| {
                this.io_tasks.remove(&io_id);
                this.tree_mutation_paths.clear();
                match result {
                    Ok(()) => {
                        this.breadcrumb_picker.invalidate_cache();
                        let affected_paths: Vec<_> = this
                            .tabs
                            .values()
                            .filter(|tab| {
                                !tab.meta.is_untitled
                                    && tree_relative_path(&tab.meta.path, &target).is_some()
                            })
                            .map(|tab| tab.meta.path.clone())
                            .collect();
                        for path in affected_paths {
                            this.handle_watch_event(
                                WatchEvent::DocumentExternallyRemoved {
                                    path_key: FilePathKey::from_path(&path),
                                    path,
                                },
                                window,
                                cx,
                            );
                        }
                        if this.workspace_epoch == epoch {
                            let parent_key = FilePathKey::from_path(&parent);
                            this.load_directory_children(epoch, parent, parent_key, window, cx);
                            if this.settings_ui.config.git_enabled {
                                this.refresh_git_status(window, cx);
                            }
                        }
                        this.report_success(pinara_core::tr!(
                            "workbench.actions.deleted_keep_buffers",
                            path = target.display()
                        ));
                    }
                    Err(err) => {
                        this.report_error(pinara_core::tr!(
                            "workbench.actions.delete_failed",
                            err = err
                        ));
                    }
                }
                cx.notify();
            });
        });
        self.io_tasks.insert(io_id, task);
    }

    // --- Document Formatting (Shift+Alt+F & Format on Save) ---

    fn resume_save_after_format(
        &mut self,
        doc_id: DocumentId,
        save_after: bool,
        close_after_save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if save_after || self.build_panel.pending_save_doc_ids.contains(&doc_id) {
            // Apply the formatter's editor change event before capturing the save version.
            let workbench = cx.entity();
            window.defer(cx, move |window, cx| {
                workbench.update(cx, |this, cx| {
                    if save_after {
                        if let SaveStart::Blocked = this.save_document_with_options(
                            doc_id,
                            false,
                            close_after_save,
                            window,
                            cx,
                        ) {
                            this.on_document_save_settled_for_build(doc_id, true, window, cx);
                        }
                    } else {
                        this.on_document_save_settled_for_build(doc_id, false, window, cx);
                    }
                });
            });
        }
    }

    pub(crate) fn format_active_document(
        &mut self,
        save_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active_id) = self.tab_strip.active_id() else {
            self.report_warning(
                pinara_core::tr!("workbench.actions.format_no_open_doc").to_string(),
            );
            cx.notify();
            return;
        };
        self.format_document_for_id(active_id, save_after, false, window, cx);
    }

    fn format_document_for_id(
        &mut self,
        doc_id: DocumentId,
        save_after: bool,
        close_after_save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(&doc_id) else {
            return;
        };
        if tab.editor.is_composing(cx) {
            self.report_warning(
                pinara_core::tr!("workbench.actions.format_ime_composing").to_string(),
            );
            cx.notify();
            return;
        }
        if tab.is_readonly() {
            if save_after {
                self.save_document(doc_id, close_after_save, window, cx);
            } else {
                self.report_warning(
                    pinara_core::tr!("workbench.actions.format_readonly").to_string(),
                );
                cx.notify();
            }
            return;
        }
        let lang_id = tab.editor.language_id();
        let start_version = tab.meta.version;
        let start_path = tab.meta.path_key.clone();
        let text = tab.editor.snapshot_text(cx);
        let file_path = (!tab.meta.is_untitled).then(|| tab.meta.path.clone());
        let working_dir = self
            .workspace_root_path()
            .map(Path::to_path_buf)
            .or_else(|| {
                file_path
                    .as_deref()
                    .and_then(Path::parent)
                    .map(Path::to_path_buf)
            })
            .unwrap_or_else(|| PathBuf::from("."));
        let custom_commands = self.settings_ui.config.format_commands.clone();
        let save_after = if let Some(previous) = self.format_tasks.remove(&doc_id) {
            previous.cancel.cancel();
            save_after || previous.save_after
        } else {
            save_after
        };
        let timeout = if save_after {
            DEFAULT_SAVE_FORMAT_TIMEOUT
        } else {
            DEFAULT_MANUAL_FORMAT_TIMEOUT
        };

        let cancel = CancelToken::new();
        let task_cancel = cancel.clone();
        if !save_after {
            self.status_notice =
                pinara_core::tr!("workbench.actions.format_doc_running").to_string();
            cx.notify();
        }

        let (tx, rx) = tokio::sync::oneshot::channel();
        self.runtime.handle().spawn(async move {
            let res = format_document_text(
                text,
                lang_id,
                file_path.as_deref(),
                &working_dir,
                &custom_commands,
                timeout,
                cancel,
            )
            .await;
            let _ = tx.send(res);
        });

        let task = cx.spawn_in(window, async move |this, window| {
            let Ok(result) = rx.await else {
                let _ = this.update_in(window, |this, window, cx| {
                    this.format_tasks.remove(&doc_id);
                    let msg =
                        pinara_core::tr!("workbench.workflow.err_save_channel_closed").to_string();
                    this.report_error(msg.clone());
                    this.push_log(msg);
                    this.on_document_save_settled_for_build(doc_id, true, window, cx);
                    cx.notify();
                });
                return;
            };
            let _ = this.update_in(window, |this, window, cx| {
                this.format_tasks.remove(&doc_id);
                match result {
                    Ok(outcome) => {
                        if let Some(tab) = this.tabs.get(&doc_id) {
                            if tab.meta.version != start_version
                                || tab.meta.path_key != start_path
                                || tab.editor.is_composing(cx)
                                || tab.is_readonly()
                            {
                                this.report_warning(
                                    pinara_core::tr!("workbench.actions.format_doc_stale")
                                        .to_string(),
                                );
                            } else if outcome.changed {
                                tab.editor
                                    .apply_formatted_text(outcome.formatted_text, window, cx);
                                this.report_success(pinara_core::tr!(
                                    "workbench.actions.format_doc_done",
                                    formatter = outcome.formatter_name
                                ));
                            } else if !save_after {
                                this.report_info(pinara_core::tr!(
                                    "workbench.actions.format_doc_unchanged",
                                    formatter = outcome.formatter_name
                                ));
                            }
                        }
                    }
                    Err(PinaraError::Cancelled(_)) => {}
                    Err(err) => {
                        if !save_after {
                            this.report_error(err.to_string());
                            this.push_log(pinara_core::tr!(
                                "workbench.actions.log_format_error",
                                err = err
                            ));
                        }
                    }
                }
                this.resume_save_after_format(doc_id, save_after, close_after_save, window, cx);
                cx.notify();
            });
        });
        self.format_tasks.insert(
            doc_id,
            PendingFormat {
                cancel: task_cancel,
                save_after,
                _task: task,
            },
        );
    }

    // --- Git Source Control Operations ---

    pub(crate) fn open_git_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.settings_ui.config.git_enabled {
            return;
        }
        self.sidebar_visible = true;
        self.sidebar_view = SidebarView::Git;
        self.refresh_git_status(window, cx);
        cx.notify();
    }

    fn reset_workspace_git(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.git_panel.reset_for_workspace(window, cx);
        if let Some(cancel) = self.editor_context.history_cancel.take() {
            cancel.cancel();
        }
        self.editor_context.history_task = Task::ready(());
        self.editor_context.history_modal_open = false;
        self.editor_context.history_loading = false;
        for (_, (cancel, _)) in self.editor_context.blame_tasks.drain() {
            cancel.cancel();
        }
        self.editor_context.blame_loading_doc = None;
    }

    pub(crate) fn workspace_git_enabled(&self) -> bool {
        self.settings_ui.config.git_enabled
            && (self.workspace.is_none() || self.cmake_project.trust_state.is_trusted())
    }

    pub(crate) fn refresh_git_status(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.workspace_git_enabled() {
            return;
        }
        if self.git_panel.busy_label.is_some() {
            self.git_panel.refresh_pending = true;
            return;
        }
        let Some(root) = self.workspace_root_path().map(Path::to_path_buf) else {
            self.git_panel.apply_snapshot(None);
            return;
        };
        self.git_panel.cancel();
        let epoch = self.git_panel.epoch;
        let ws_epoch = self.workspace_epoch;
        let cancel = CancelToken::new();
        self.git_panel.cancel = Some(cancel.clone());
        self.git_panel.loading = true;
        let configured_git = self.settings_ui.config.git_path.clone();

        let (tx, rx) = tokio::sync::oneshot::channel();
        self.runtime.handle().spawn(async move {
            let res = refresh_repo_snapshot(root, configured_git, cancel).await;
            let _ = tx.send(res);
        });

        self.git_panel.task = cx.spawn_in(window, async move |this, window| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, _window, cx| {
                if this.git_panel.epoch != epoch || this.workspace_epoch != ws_epoch {
                    return;
                }
                this.git_panel.loading = false;
                this.git_panel.cancel = None;
                match result {
                    Ok(snap) => {
                        this.git_panel.error = None;
                        this.git_panel.apply_snapshot(snap);
                    }
                    Err(PinaraError::Cancelled(_)) => {}
                    Err(err) => {
                        this.git_panel.error = Some(err.to_string());
                        this.notices
                            .error(pinara_core::tr!("git.panel.error_retry_hint", err = err));
                    }
                }
                cx.notify();
            });
        });
    }

    pub(crate) fn git_switch_branch(
        &mut self,
        branch: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let configured_git = self.settings_ui.config.git_path.clone();
        let target_label = branch.clone();
        self.run_git_mutation(
            pinara_core::tr!(
                "workbench.actions.git_switching_branch",
                branch = &target_label
            ),
            pinara_core::tr!(
                "workbench.actions.git_switched_branch",
                branch = &target_label
            ),
            window,
            cx,
            move |cancel| async move {
                git_checkout_branch(repo_root, branch, configured_git, cancel)
                    .await
                    .map(|()| String::new())
            },
        );
    }

    pub(crate) fn git_stage_single_file(
        &mut self,
        rel_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let configured_git = self.settings_ui.config.git_path.clone();
        self.run_git_mutation(
            pinara_core::tr!("workbench.actions.git_staging").to_string(),
            pinara_core::tr!("workbench.actions.git_staged_file", path = &rel_path),
            window,
            cx,
            move |cancel| async move {
                git_stage_paths(repo_root, vec![rel_path], configured_git, cancel)
                    .await
                    .map(|()| String::new())
            },
        );
    }

    pub(crate) fn git_unstage_single_file(
        &mut self,
        rel_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let configured_git = self.settings_ui.config.git_path.clone();
        self.run_git_mutation(
            pinara_core::tr!("workbench.actions.git_unstaging").to_string(),
            pinara_core::tr!("workbench.actions.git_unstaged_file", path = &rel_path),
            window,
            cx,
            move |cancel| async move {
                git_unstage_paths(repo_root, vec![rel_path], configured_git, cancel)
                    .await
                    .map(|()| String::new())
            },
        );
    }

    pub(crate) fn git_stage_all_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let configured_git = self.settings_ui.config.git_path.clone();
        self.run_git_mutation(
            pinara_core::tr!("workbench.actions.git_staging_all").to_string(),
            pinara_core::tr!("workbench.actions.git_staged_all").to_string(),
            window,
            cx,
            move |cancel| async move {
                git_stage_all(repo_root, configured_git, cancel)
                    .await
                    .map(|()| String::new())
            },
        );
    }

    pub(crate) fn git_unstage_all_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let configured_git = self.settings_ui.config.git_path.clone();
        self.run_git_mutation(
            pinara_core::tr!("workbench.actions.git_unstaging_all").to_string(),
            pinara_core::tr!("workbench.actions.git_unstaged_all").to_string(),
            window,
            cx,
            move |cancel| async move {
                git_unstage_all(repo_root, configured_git, cancel)
                    .await
                    .map(|()| String::new())
            },
        );
    }

    pub(crate) fn git_pull_repo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let configured_git = self.settings_ui.config.git_path.clone();
        self.run_git_mutation(
            pinara_core::tr!("workbench.actions.git_pulling").to_string(),
            pinara_core::tr!("workbench.actions.git_pulled").to_string(),
            window,
            cx,
            move |cancel| async move { git_pull(repo_root, configured_git, cancel).await },
        );
    }

    fn run_git_mutation<F, Fut>(
        &mut self,
        busy_label: String,
        success_notice: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        op: F,
    ) where
        F: FnOnce(CancelToken) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<String, PinaraError>> + Send + 'static,
    {
        self.run_git_mutation_logged(
            busy_label.clone(),
            busy_label,
            success_notice,
            window,
            cx,
            op,
        );
    }

    /// Compares HEAD or the index with the worktree, keeping an open buffer editable.
    pub(crate) fn open_git_file_diff(
        &mut self,
        rel_path: String,
        staging_group: Option<pinara_core::GitCommitGroup>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.git_panel.snapshot.as_ref() else {
            return;
        };
        let repo_root = repo.repo_root.clone();
        let abs_path = repo_root.join(&rel_path);
        let entry = repo.entries.iter().find(|entry| entry.rel_path == rel_path);
        let untracked = entry.is_some_and(|entry| entry.is_untracked());
        let worktree_renamed = entry.is_some_and(|entry| {
            entry.worktree_status == Some(pinara_core::GitChangeKind::Renamed)
        });
        let base_path = entry
            .and_then(|entry| entry.orig_path.clone())
            .unwrap_or_else(|| rel_path.clone());
        let configured_git = self.settings_ui.config.git_path.clone();
        let staged = staging_group == Some(pinara_core::GitCommitGroup::Staged);
        let from_index = staging_group.is_some() && !staged;
        let editable_tab = (staging_group.is_none() && !untracked)
            .then(|| self.tab_strip.find_by_path(&abs_path))
            .flatten();
        let comparison_id = self.alloc_io_task_id();
        if let Some(tab) = editable_tab.and_then(|id| self.tabs.get_mut(&id)) {
            tab.pending_comparison = Some(comparison_id);
        }
        let (epoch, cancel) = self.git_panel.begin_comparison();
        let workspace_cancel = self.git_panel.workspace_cancel.clone();
        let path = abs_path.clone();
        let title = rel_path.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.runtime.handle().spawn(async move {
            let result: Result<_, PinaraError> = async {
                let left_path = if from_index && !worktree_renamed {
                    rel_path.clone()
                } else {
                    base_path
                };
                let left = if untracked {
                    String::new()
                } else {
                    git_show_file_revision(
                        repo_root.clone(),
                        left_path,
                        from_index,
                        configured_git.clone(),
                        cancel.clone(),
                    )
                    .await?
                    .unwrap_or_default()
                };
                let right = if staged {
                    git_show_file_revision(
                        repo_root,
                        rel_path,
                        true,
                        configured_git,
                        cancel.clone(),
                    )
                    .await?
                    .unwrap_or_default()
                } else if editable_tab.is_some() {
                    String::new()
                } else {
                    match tokio::select! {
                        result = load_document(DocumentId(0), path, None) => result,
                        _ = cancel.cancelled() => return Err(PinaraError::Cancelled(
                            pinara_core::tr!("engine.git.cancelled").to_string(),
                        )),
                        _ = tokio::time::sleep(Duration::from_secs(12)) => return Err(
                            PinaraError::GitFailed(pinara_core::tr!(
                                "engine.git.command_timeout", secs = 12,
                            )),
                        ),
                    } {
                        Ok(doc) => doc.normalized_text,
                        Err(PinaraError::FileIo { source, .. })
                            if source.kind() == std::io::ErrorKind::NotFound =>
                        {
                            String::new()
                        }
                        Err(err) => return Err(err),
                    }
                };
                let stat = untracked.then(|| pinara_core::GitLineStat {
                    added: right.lines().count(),
                    removed: 0,
                    binary: right.contains('\0'),
                });
                Ok((left, right, stat))
            }
            .await;
            let _ = tx.send(result);
        });
        self.git_panel.comparison_task = cx.spawn_in(window, async move |this, window| {
            let result = rx
                .await
                .unwrap_or_else(|err| Err(PinaraError::GitFailed(err.to_string())));
            let _ = this.update_in(window, |this, window, cx| {
                if workspace_cancel.is_cancelled() || this.git_panel.comparison_epoch != epoch {
                    return;
                }
                this.git_panel.comparison_cancel = None;
                match result {
                    Ok((left, right, stat)) => {
                        if let Some(stat) = stat
                            && let Some(entry) = this.git_panel.snapshot.as_mut().and_then(|repo| {
                                repo.entries
                                    .iter_mut()
                                    .find(|entry| entry.rel_path == title && entry.is_untracked())
                            })
                        {
                            entry.unstaged_stat = Some(stat);
                            entry.whole_stat = Some(stat);
                        }
                        let mut editor = |text| {
                            let mut ed =
                                EditorAdapter::new_with_text(text, Some(&abs_path), window, cx);
                            ed.apply_settings(&this.settings_ui.config, window, cx);
                            ed
                        };
                        let left = editor(left);
                        if let Some(doc_id) = editable_tab {
                            if let Some(tab) = this.tabs.get_mut(&doc_id)
                                && tab.meta.path_key == FilePathKey::from_path(&abs_path)
                                && tab.pending_comparison == Some(comparison_id)
                            {
                                tab.set_comparison(Some((left, "Git HEAD".to_string())));
                                this.activate_tab(doc_id, window, cx);
                            }
                        } else {
                            this.git_panel.comparison =
                                Some(crate::panels::git::GitFileComparison {
                                    path: title,
                                    staged,
                                    from_index,
                                    revisions: None,
                                    left,
                                    right: editor(right),
                                });
                        }
                        this.status_notice.clear();
                    }
                    Err(PinaraError::Cancelled(_)) => {}
                    Err(err) => {
                        this.report_error(pinara_core::tr!(
                            "workbench.actions.git_read_revision_failed",
                            err = err,
                        ));
                    }
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    // --- New GPUI Action Handlers ---

    fn on_format_document(
        &mut self,
        _: &FormatDocument,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.format_active_document(false, window, cx);
    }

    fn on_find_in_editor(&mut self, _: &FindInEditor, window: &mut Window, cx: &mut Context<Self>) {
        self.open_editor_find_bar(false, window, cx);
    }

    fn on_replace_in_editor(
        &mut self,
        _: &ReplaceInEditor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_editor_find_bar(true, window, cx);
    }

    fn on_go_to_line(&mut self, _: &GoToLine, window: &mut Window, cx: &mut Context<Self>) {
        if !self.workbench_modal_open() {
            self.open_goto_line_bar(window, cx);
        }
    }

    fn on_open_git_panel(&mut self, _: &OpenGitPanel, window: &mut Window, cx: &mut Context<Self>) {
        self.open_git_sidebar(window, cx);
    }

    fn on_toggle_read_only(
        &mut self,
        _: &ToggleReadOnly,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_active_tab_readonly(cx);
    }

    fn on_find_references(
        &mut self,
        _: &FindReferences,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.trigger_active_find_references(window, cx);
    }

    fn on_paste_as_plain_text(
        &mut self,
        _: &PasteAsPlainText,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.workbench_modal_open() {
            self.paste_active_as_plain_text(window, cx);
        }
    }

    // --- Editor Right-Click Context Menu Capabilities ---

    pub fn trigger_active_find_references(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active_id) = self.tab_strip.active_id() else {
            self.report_warning(pinara_core::tr!("workbench.actions.refs_no_open_doc").to_string());
            cx.notify();
            return;
        };
        let Some(tab) = self.tabs.get(&active_id) else {
            return;
        };
        let snap = self.lsp_state.service.snapshot();
        if !snap.status.is_active() || !snap.features.references_supported {
            self.editor_context.references_loading = false;
            self.editor_context.references_items.clear();
            self.editor_context.references_error =
                Some(pinara_core::tr!("workbench.actions.refs_unsupported_detail").to_string());
            self.results_tab = Some(ResultsTab::References);
            self.report_warning(
                pinara_core::tr!("workbench.actions.refs_unavailable_notice").to_string(),
            );
            cx.notify();
            return;
        }

        let position = tab.editor.cursor_lsp_position(snap.position_encoding, cx);
        let symbol_hint = {
            let state = tab.editor.entity().read(cx);
            let sel = state.selected_value();
            if !sel.trim().is_empty() && !sel.contains('\n') {
                sel.trim().to_string()
            } else {
                format!("{}:{}", tab.meta.display_name(), position.line + 1)
            }
        };

        if let Some(prev) = self.editor_context.references_cancel.take() {
            prev.cancel();
        }
        self.editor_context.references_epoch = self.editor_context.references_epoch.wrapping_add(1);
        let epoch = self.editor_context.references_epoch;
        let cancel = CancelToken::new();
        self.editor_context.references_cancel = Some(cancel.clone());
        self.editor_context.references_loading = true;
        self.editor_context.references_symbol = symbol_hint;
        self.editor_context.references_error = None;
        self.editor_context.references_items.clear();
        self.results_tab = Some(ResultsTab::References);
        self.status_notice = pinara_core::tr!("workbench.actions.refs_searching").to_string();
        cx.notify();

        let service = self.lsp_state.service.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.runtime.handle().spawn(async move {
            let res = service
                .request_references(active_id, position, true, None, Some(cancel))
                .await;
            let _ = tx.send(res);
        });

        self.editor_context.references_task = cx.spawn_in(window, async move |this, window| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, _window, cx| {
                if this.editor_context.references_epoch != epoch {
                    return;
                }
                this.editor_context.references_loading = false;
                this.editor_context.references_cancel = None;
                match result {
                    Ok(LspFeatureOutcome::Fresh {
                        value: links,
                        encoding,
                        ..
                    }) => {
                        let items: Vec<ReferenceResultItem> = links
                            .into_iter()
                            .map(|link| {
                                let display_path = link
                                    .target_path
                                    .as_deref()
                                    .map(|p| {
                                        this.workspace
                                            .as_ref()
                                            .map(|ws| ws.relative_display(p))
                                            .unwrap_or_else(|| p.display().to_string())
                                    })
                                    .unwrap_or_else(|| link.target_uri.clone());
                                let line_1based = link.target_selection_range.start.line + 1;
                                let col_1based = link.target_selection_range.start.character + 1;
                                let preview = link
                                    .target_path
                                    .as_deref()
                                    .and_then(|p| this.tab_strip.find_by_path(p))
                                    .and_then(|id| this.tabs.get(&id))
                                    .map(|t| t.editor.line_preview(line_1based, cx))
                                    .unwrap_or_default();
                                ReferenceResultItem {
                                    uri: link.target_uri,
                                    path: link.target_path,
                                    display_path,
                                    lsp_position: link.target_selection_range.start,
                                    encoding,
                                    line_1based,
                                    col_1based,
                                    preview,
                                }
                            })
                            .collect();
                        let count = items.len();
                        this.editor_context.references_items = items;
                        this.report_info(if count == 0 {
                            pinara_core::tr!("workbench.actions.refs_none_found").to_string()
                        } else {
                            pinara_core::tr!("workbench.actions.refs_found_count", count = count)
                        });
                    }
                    Ok(LspFeatureOutcome::Stale(_)) => {
                        this.report_warning(
                            pinara_core::tr!("workbench.actions.refs_stale").to_string(),
                        );
                    }
                    Ok(LspFeatureOutcome::Unavailable) => {
                        this.editor_context.references_error = Some(
                            pinara_core::tr!("workbench.actions.refs_lsp_unavailable").to_string(),
                        );
                        this.notices.error(
                            pinara_core::tr!("workbench.actions.refs_lsp_unavailable").into(),
                        );
                    }
                    Err(err) => {
                        let msg = pinara_core::tr!("workbench.actions.refs_failed", err = err);
                        this.editor_context.references_error = Some(msg.clone());
                        this.report_error(msg);
                    }
                }
                cx.notify();
            });
        });
    }

    pub fn add_bookmark_at_active_line(&mut self, cx: &mut Context<Self>) {
        let Some(active_id) = self.tab_strip.active_id() else {
            return;
        };
        let Some(tab) = self.tabs.get(&active_id) else {
            return;
        };
        let line_1based = tab.editor.cursor_position(cx).line + 1;
        let preview = tab.editor.line_preview(line_1based, cx);
        let is_untitled = tab.meta.is_untitled;
        let path = (!is_untitled).then(|| tab.meta.path.clone());
        let path_key = (!is_untitled).then(|| tab.meta.path_key.clone());
        let display_path = if is_untitled {
            tab.meta.display_name()
        } else {
            self.workspace
                .as_ref()
                .map(|ws| ws.relative_display(&tab.meta.path))
                .unwrap_or_else(|| tab.meta.path.display().to_string())
        };
        let added = self.editor_context.add_bookmark(EditorBookmark {
            doc_id: Some(active_id),
            path,
            path_key,
            display_path: display_path.clone(),
            line_1based,
            preview,
        });
        self.sync_bookmarks_for_tab(active_id, cx);
        self.report_success(if added {
            pinara_core::tr!(
                "workbench.actions.bookmark_added",
                path = display_path,
                line = line_1based
            )
        } else {
            pinara_core::tr!(
                "workbench.actions.bookmark_exists",
                path = display_path,
                line = line_1based
            )
        });
        cx.notify();
    }

    pub fn remove_bookmark_at_active_line(&mut self, cx: &mut Context<Self>) {
        let Some(active_id) = self.tab_strip.active_id() else {
            return;
        };
        let Some(tab) = self.tabs.get(&active_id) else {
            return;
        };
        let line_1based = tab.editor.cursor_position(cx).line + 1;
        let path_key = (!tab.meta.is_untitled).then(|| tab.meta.path_key.clone());
        let removed =
            self.editor_context
                .remove_bookmark(active_id, path_key.as_ref(), line_1based);
        self.sync_bookmarks_for_tab(active_id, cx);
        if removed {
            self.report_success(pinara_core::tr!(
                "workbench.actions.bookmark_removed_line",
                line = line_1based
            ));
        }
        cx.notify();
    }

    pub fn remove_bookmark_by_index(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix >= self.editor_context.bookmarks.len() {
            return;
        }
        let removed = self.editor_context.bookmarks.remove(ix);
        let tab_ids: Vec<DocumentId> = self.tabs.keys().copied().collect();
        for id in tab_ids {
            self.sync_bookmarks_for_tab(id, cx);
        }
        self.report_success(pinara_core::tr!(
            "workbench.actions.bookmark_removed",
            path = removed.display_path,
            line = removed.line_1based
        ));
        cx.notify();
    }

    pub fn clear_all_bookmarks(&mut self, cx: &mut Context<Self>) {
        self.editor_context.bookmarks.clear();
        let tab_ids: Vec<DocumentId> = self.tabs.keys().copied().collect();
        for id in tab_ids {
            self.sync_bookmarks_for_tab(id, cx);
        }
        self.report_success(pinara_core::tr!("workbench.actions.bookmarks_cleared").to_string());
        cx.notify();
    }

    pub fn open_bookmarks_modal(&mut self, cx: &mut Context<Self>) {
        self.editor_context.bookmarks_modal_open = true;
        cx.notify();
    }

    pub fn sync_bookmarks_for_tab(&mut self, doc_id: DocumentId, cx: &mut Context<Self>) {
        let Some(path_key) = self
            .tabs
            .get(&doc_id)
            .map(|t| (!t.meta.is_untitled).then(|| t.meta.path_key.clone()))
        else {
            return;
        };
        let rows = self
            .editor_context
            .bookmark_rows_for_tab(doc_id, path_key.as_ref());
        if let Some(tab) = self.tabs.get_mut(&doc_id) {
            tab.editor.set_bookmark_rows(rows, cx);
        }
    }

    pub fn jump_to_bookmark(
        &mut self,
        doc_id: Option<DocumentId>,
        path: Option<PathBuf>,
        line_1based: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.record_navigation(cx);
        self.editor_context.bookmarks_modal_open = false;
        let existing_id = path
            .as_deref()
            .and_then(|p| self.tab_strip.find_by_path(p))
            .or_else(|| doc_id.filter(|id| self.tabs.contains_key(id)));
        if let Some(target_id) = existing_id {
            self.build_panel.diagnostics.pending_navigation = None;
            self.activate_tab(target_id, window, cx);
            if let Some(tab) = self.tabs.get(&target_id) {
                tab.editor.jump_to_line_column(
                    line_1based,
                    None,
                    bookmark_column_unit(),
                    window,
                    cx,
                );
            }
            self.report_info(pinara_core::tr!(
                "workbench.actions.bookmark_jumped",
                line = line_1based
            ));
            cx.notify();
            return;
        }
        if let Some(file_path) = path {
            self.build_panel.diagnostics.pending_navigation = Some(PendingDiagnosticNavigation {
                target_key: FilePathKey::from_path(&file_path),
                target: JumpTarget::Bookmark(line_1based),
                workspace_epoch: self.workspace_epoch,
            });
            self.open_path(file_path, window, cx);
        }
        cx.notify();
    }

    pub fn format_active_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active_id) = self.tab_strip.active_id() else {
            return;
        };
        let Some(tab) = self.tabs.get(&active_id) else {
            return;
        };
        if tab.editor.is_composing(cx) {
            self.report_warning(
                pinara_core::tr!("workbench.actions.format_ime_composing").to_string(),
            );
            cx.notify();
            return;
        }
        if tab.is_readonly() {
            self.report_warning(pinara_core::tr!("workbench.actions.format_readonly").to_string());
            cx.notify();
            return;
        }
        let sel_range = tab.editor.selected_byte_range(cx);
        if sel_range.is_empty() {
            self.report_warning(pinara_core::tr!("workbench.actions.format_sel_empty").to_string());
            cx.notify();
            return;
        }
        let (start_line, start_col, end_line, end_col) = tab.editor.selected_positions_1based(cx);
        let lang_id = tab.editor.language_id();
        let start_version = tab.meta.version;
        let start_path = tab.meta.path_key.clone();
        let full_text = tab.editor.snapshot_text(cx);
        let file_path = (!tab.meta.is_untitled).then(|| tab.meta.path.clone());
        let working_dir = self
            .workspace_root_path()
            .map(Path::to_path_buf)
            .or_else(|| {
                file_path
                    .as_deref()
                    .and_then(Path::parent)
                    .map(Path::to_path_buf)
            })
            .unwrap_or_else(|| PathBuf::from("."));
        let custom_commands = self.settings_ui.config.format_commands.clone();
        if let Some(previous) = self.format_tasks.remove(&active_id) {
            previous.cancel.cancel();
        }
        let cancel = CancelToken::new();
        let task_cancel = cancel.clone();
        self.status_notice = pinara_core::tr!("workbench.actions.format_sel_running").to_string();
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        let start_byte = sel_range.start;
        let end_byte = sel_range.end;
        let format_range = pinara_core::SelectionFormatRange {
            start_byte,
            end_byte,
            start_line_1based: start_line,
            start_col_1based: start_col,
            end_line_1based: end_line,
            end_col_1based: end_col,
        };
        self.runtime.handle().spawn(async move {
            let res = format_selection_text(
                full_text,
                format_range,
                lang_id,
                file_path.as_deref(),
                &working_dir,
                &custom_commands,
                DEFAULT_MANUAL_FORMAT_TIMEOUT,
                cancel,
            )
            .await;
            let _ = tx.send(res);
        });

        let task = cx.spawn_in(window, async move |this, window| {
            let result = rx
                .await
                .unwrap_or_else(|err| Err(PinaraError::InvalidState(err.to_string())));
            let _ = this.update_in(window, |this, window, cx| {
                this.format_tasks.remove(&active_id);
                match result {
                    Ok(outcome) => {
                        if let Some(tab) = this.tabs.get(&active_id) {
                            if tab.meta.version != start_version
                                || tab.meta.path_key != start_path
                                || tab.editor.is_composing(cx)
                                || tab.is_readonly()
                            {
                                this.report_warning(
                                    pinara_core::tr!("workbench.actions.format_sel_stale")
                                        .to_string(),
                                );
                            } else if !outcome.changed {
                                this.report_info(pinara_core::tr!(
                                    "workbench.actions.format_sel_unchanged",
                                    formatter = outcome.formatter_name
                                ));
                            } else if outcome.replaces_whole_document {
                                tab.editor
                                    .apply_formatted_text(outcome.formatted_text, window, cx);
                                this.report_success(pinara_core::tr!(
                                    "workbench.actions.format_sel_done",
                                    formatter = outcome.formatter_name
                                ));
                            } else if tab.editor.selected_byte_range(cx) == (start_byte..end_byte) {
                                tab.editor.replace_selected_text(
                                    outcome.formatted_text,
                                    window,
                                    cx,
                                );
                                this.report_success(pinara_core::tr!(
                                    "workbench.actions.format_sel_done",
                                    formatter = outcome.formatter_name
                                ));
                            } else {
                                this.report_warning(
                                    pinara_core::tr!(
                                        "workbench.actions.format_sel_changed_skipped"
                                    )
                                    .to_string(),
                                );
                            }
                        }
                    }
                    Err(PinaraError::Cancelled(_)) => {}
                    Err(err) => {
                        this.report_error(err.to_string());
                        this.push_log(pinara_core::tr!(
                            "workbench.actions.log_format_sel_error",
                            err = err
                        ));
                    }
                }
                this.resume_save_after_format(active_id, false, false, window, cx);
                cx.notify();
            });
        });

        self.format_tasks.insert(
            active_id,
            PendingFormat {
                cancel: task_cancel,
                save_after: false,
                _task: task,
            },
        );
    }

    pub fn paste_active_as_plain_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active_id) = self.tab_strip.active_id() else {
            return;
        };
        let Some(tab) = self.tabs.get(&active_id) else {
            return;
        };
        if tab.is_readonly() {
            self.report_warning(pinara_core::tr!("workbench.actions.paste_readonly").to_string());
            cx.notify();
            return;
        }
        let Some(text) = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .filter(|t| !t.is_empty())
        else {
            return;
        };
        if tab.editor.is_composing(cx) {
            self.report_warning(pinara_core::tr!("editor.commands.composing").to_string());
            cx.notify();
            return;
        }
        self.inspect_untitled_paste(active_id, window, cx);
        tab.editor.paste_plain_text(&text, window, cx);
        cx.notify();
    }

    pub fn copy_active_code_reference(&mut self, cx: &mut Context<Self>) {
        self.copy_code_reference(false, cx);
    }

    fn copy_code_reference(&mut self, absolute: bool, cx: &mut Context<Self>) {
        let Some(active_id) = self.tab_strip.active_id() else {
            return;
        };
        let Some(tab) = self.tabs.get(&active_id) else {
            return;
        };
        let display_path = if tab.meta.is_untitled {
            tab.meta.display_name()
        } else if absolute {
            pinara_core::strip_windows_verbatim_prefix(&tab.meta.path)
                .display()
                .to_string()
        } else {
            self.workspace
                .as_ref()
                .map(|ws| ws.relative_display(&tab.meta.path))
                .unwrap_or_else(|| tab.meta.path.display().to_string())
        };
        let (start_line, end_line) = tab.editor.selected_line_range_1based(cx);
        let reference = pinara_core::format_code_reference(&display_path, start_line, end_line);
        let notice = pinara_core::tr!("workbench.actions.copied_code_ref", reference = &reference);
        self.copy_text_to_clipboard(reference, &notice, cx);
    }

    pub fn show_active_selection_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active_id) = self.tab_strip.active_id() else {
            return;
        };
        let Some(tab) = self.tabs.get(&active_id) else {
            return;
        };
        if tab.meta.is_untitled {
            self.report_warning(
                pinara_core::tr!("workbench.actions.git_history_untitled").to_string(),
            );
            cx.notify();
            return;
        }
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            self.report_warning(
                pinara_core::tr!("workbench.actions.git_history_not_repo").to_string(),
            );
            cx.notify();
            return;
        };
        let Some(rel_path) = repo_relative_path(&repo_root, &tab.meta.path) else {
            self.report_warning(
                pinara_core::tr!("workbench.actions.git_file_outside_repo").to_string(),
            );
            cx.notify();
            return;
        };
        let (start_line, end_line) = tab.editor.selected_line_range_1based(cx);
        let title = pinara_core::format_code_reference(&rel_path, start_line, end_line);

        if let Some(prev) = self.editor_context.history_cancel.take() {
            prev.cancel();
        }
        self.editor_context.history_epoch = self.editor_context.history_epoch.wrapping_add(1);
        let epoch = self.editor_context.history_epoch;
        let cancel = CancelToken::new();
        self.editor_context.history_cancel = Some(cancel.clone());
        self.editor_context.history_modal_open = true;
        self.editor_context.history_loading = true;
        self.editor_context.history_title = title;
        self.editor_context.history_entries.clear();
        self.editor_context.history_selected_ix = 0;
        self.editor_context.history_error = None;
        cx.notify();

        let git_override = self.settings_ui.config.git_path.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.runtime.handle().spawn(async move {
            let res = git_selection_history(
                repo_root,
                rel_path,
                start_line,
                end_line,
                50,
                git_override,
                cancel,
            )
            .await;
            let _ = tx.send(res);
        });

        self.editor_context.history_task = cx.spawn_in(window, async move |this, window| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, _window, cx| {
                if this.editor_context.history_epoch != epoch {
                    return;
                }
                this.editor_context.history_loading = false;
                this.editor_context.history_cancel = None;
                match result {
                    Ok(entries) => {
                        this.editor_context.history_entries = entries;
                        this.editor_context.history_selected_ix = 0;
                    }
                    Err(PinaraError::Cancelled(_)) => {}
                    Err(err) => {
                        this.editor_context.history_error = Some(err.to_string());
                        this.notices.error(err.to_string());
                    }
                }
                cx.notify();
            });
        });
    }

    pub fn toggle_active_git_blame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active_id) = self.tab_strip.active_id() else {
            return;
        };
        if self
            .tabs
            .get(&active_id)
            .is_some_and(|t| t.editor.has_blame_active())
        {
            self.clear_git_blame_for_doc(active_id, cx);
            return;
        }
        let Some(tab) = self.tabs.get(&active_id) else {
            return;
        };
        if tab.meta.is_untitled {
            self.report_warning(
                pinara_core::tr!("workbench.actions.git_blame_untitled").to_string(),
            );
            cx.notify();
            return;
        }
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            self.report_warning(
                pinara_core::tr!("workbench.actions.git_blame_not_repo").to_string(),
            );
            cx.notify();
            return;
        };
        let Some(rel_path) = repo_relative_path(&repo_root, &tab.meta.path) else {
            self.report_warning(
                pinara_core::tr!("workbench.actions.git_file_outside_repo").to_string(),
            );
            cx.notify();
            return;
        };
        let start_path = tab.meta.path_key.clone();
        if let Some((prev_cancel, _)) = self.editor_context.blame_tasks.remove(&active_id) {
            prev_cancel.cancel();
        }
        let cancel = CancelToken::new();
        let task_cancel = cancel.clone();
        self.editor_context.blame_loading_doc = Some(active_id);
        self.status_notice = pinara_core::tr!("workbench.actions.git_blame_running").to_string();
        cx.notify();

        let git_override = self.settings_ui.config.git_path.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.runtime.handle().spawn(async move {
            let res = git_blame_file(repo_root, rel_path, git_override, cancel).await;
            let _ = tx.send(res);
        });

        let task = cx.spawn_in(window, async move |this, window| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, _window, cx| {
                this.editor_context.blame_tasks.remove(&active_id);
                if this.editor_context.blame_loading_doc == Some(active_id) {
                    this.editor_context.blame_loading_doc = None;
                }
                match result {
                    Ok(lines) => {
                        let count = lines.len();
                        if let Some(tab) = this.tabs.get_mut(&active_id)
                            && tab.meta.path_key == start_path
                        {
                            tab.editor.set_blame_lines(lines, cx);
                            this.report_success(pinara_core::tr!(
                                "workbench.actions.git_blame_enabled",
                                count = count
                            ));
                        }
                    }
                    Err(PinaraError::Cancelled(_)) => {}
                    Err(err) => {
                        this.report_error(err.to_string());
                        this.push_log(pinara_core::tr!(
                            "workbench.actions.log_git_blame_error",
                            err = err
                        ));
                    }
                }
                cx.notify();
            });
        });

        self.editor_context
            .blame_tasks
            .insert(active_id, (task_cancel, task));
    }

    pub fn clear_git_blame_for_doc(&mut self, doc_id: DocumentId, cx: &mut Context<Self>) {
        if let Some((cancel, _)) = self.editor_context.blame_tasks.remove(&doc_id) {
            cancel.cancel();
        }
        if self.editor_context.blame_loading_doc == Some(doc_id) {
            self.editor_context.blame_loading_doc = None;
        }
        if let Some(tab) = self.tabs.get_mut(&doc_id) {
            tab.editor.clear_blame_lines(cx);
        }
        self.report_info(pinara_core::tr!("workbench.actions.git_blame_disabled").to_string());
        cx.notify();
    }

    // Test inspection helpers
    #[cfg(test)]
    pub fn document_banner(&self) -> Option<&DocumentBanner> {
        self.document_banner.as_ref()
    }
    #[cfg(test)]
    pub fn document_meta(&self) -> Option<&pinara_core::DocumentMeta> {
        self.active_tab().map(|t| &t.meta)
    }

    #[cfg(test)]
    pub fn tab_meta(&self, doc_id: DocumentId) -> Option<&pinara_core::DocumentMeta> {
        self.tabs.get(&doc_id).map(|t| &t.meta)
    }

    #[cfg(test)]
    pub fn open_tab_count(&self) -> usize {
        self.tab_strip.len()
    }

    #[cfg(test)]
    pub fn active_tab_id(&self) -> Option<DocumentId> {
        self.tab_strip.active_id()
    }

    #[cfg(test)]
    pub fn tab_display_labels(&self) -> Vec<(DocumentId, String)> {
        self.tab_strip.display_labels()
    }

    #[cfg(test)]
    pub fn has_pending_close(&self) -> bool {
        self.pending_close.is_some()
    }

    #[cfg(test)]
    pub fn pending_close_is_window_close(&self) -> bool {
        self.pending_close
            .as_ref()
            .is_some_and(|p| matches!(p, PendingCloseAction::Close(p) if p.close_window_after))
    }

    #[cfg(test)]
    pub fn external_reload_count(&self) -> u64 {
        self.external_reload_count
    }

    #[cfg(test)]
    pub fn workspace_tree(&self) -> Option<&WorkspaceTree> {
        self.workspace.as_ref()
    }

    #[cfg(test)]
    pub fn editor_adapter(&self) -> &EditorAdapter {
        &self
            .active_tab()
            .expect("test expected an active open tab")
            .editor
    }

    #[cfg(test)]
    pub fn editor_adapter_mut(&mut self) -> &mut EditorAdapter {
        &mut self
            .active_tab_mut()
            .expect("test expected an active open tab")
            .editor
    }

    #[cfg(test)]
    pub fn has_running_process(&self) -> bool {
        matches!(self.process_state, ProcessUiState::Running { .. })
    }

    #[cfg(test)]
    pub fn process_summary(&self) -> Option<&str> {
        match &self.process_state {
            ProcessUiState::Finished { summary } => Some(summary.as_str()),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn output_log_joined(&self) -> String {
        self.output_lines
            .iter()
            .map(|(_, line)| line.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[cfg(test)]
    pub fn is_tool_settings_open(&self) -> bool {
        self.tools_settings.open
    }

    #[cfg(test)]
    pub fn tools_probe_report(&self) -> Option<&ToolchainProbeReport> {
        self.tools_settings.report.as_ref()
    }

    #[cfg(test)]
    pub fn is_tools_probing(&self) -> bool {
        self.tools_settings.is_any_probing()
    }

    #[cfg(test)]
    pub fn tools_config_loaded(&self) -> bool {
        self.tools_settings.config_loaded
    }

    #[cfg(test)]
    pub fn tools_config_load_error(&self) -> Option<&str> {
        self.tools_settings.config_load_error.as_deref()
    }

    #[cfg(test)]
    pub fn tools_config_dirty(&self) -> bool {
        self.tools_settings.dirty
    }

    #[cfg(test)]
    pub fn tools_saving(&self) -> bool {
        self.tools_settings.saving
    }

    // B-01 accessors (reusable by B-02 / L-03 and integration tests)
    #[allow(dead_code)]
    pub fn is_cmake_project_open(&self) -> bool {
        self.sidebar_visible && self.sidebar_view == SidebarView::Cmake
    }

    #[allow(dead_code)]
    pub fn workspace_trust_state(&self) -> WorkspaceTrustState {
        self.cmake_project.trust_state
    }

    #[allow(dead_code)]
    pub fn is_workspace_trust_modal_open(&self) -> bool {
        self.workspace_trust_modal.is_some()
    }

    #[allow(dead_code)]
    pub fn cmake_preset_catalog(&self) -> Option<&CmakePresetCatalog> {
        self.cmake_project.presets.as_ref()
    }

    #[allow(dead_code)]
    pub fn selected_cmake_preset(&self) -> Option<&str> {
        self.cmake_project.selected_preset.as_deref()
    }

    #[allow(dead_code)]
    pub fn selected_cmake_target(&self) -> Option<&CmakeTargetModel> {
        self.cmake_project.active_target_model()
    }

    #[allow(dead_code)]
    pub fn cmake_file_api_snapshot(&self) -> Option<&CmakeFileApiSnapshot> {
        self.cmake_project.file_api.as_ref()
    }

    #[allow(dead_code)]
    pub fn is_cmake_inspecting(&self) -> bool {
        self.cmake_project.inspecting
    }

    #[allow(dead_code)]
    pub fn is_cmake_configuring(&self) -> bool {
        self.cmake_project.configuring
    }

    #[allow(dead_code)]
    pub fn cmake_project_config(&self) -> &ProjectConfig {
        &self.cmake_project.project_config
    }

    #[allow(dead_code)]
    pub fn cmake_project_config_error(&self) -> Option<&str> {
        self.cmake_project.project_config_error.as_deref()
    }

    #[allow(dead_code)]
    pub fn cmake_preset_draft_preview(&self) -> Option<&MinimalPresetPreview> {
        self.cmake_project.preset_draft_preview.as_ref()
    }

    #[allow(dead_code)]
    pub fn is_saving_project_config(&self) -> bool {
        self.cmake_project.saving_project_config
    }

    #[allow(dead_code)]
    pub fn is_writing_cmake_presets(&self) -> bool {
        self.cmake_project.writing_presets
    }

    // B-02 accessors (reusable by B-03 / B-04 and integration tests)
    #[allow(dead_code)]
    pub fn is_building(&self) -> bool {
        self.build_panel.running || self.build_panel.pending_build_after_save.is_some()
    }

    #[allow(dead_code)]
    pub fn build_status(&self) -> BuildStatus {
        self.build_panel.current_status()
    }

    #[allow(dead_code)]
    pub fn last_build_run(&self) -> Option<&BuildRunSummary> {
        self.build_panel.last_run.as_ref()
    }

    #[allow(dead_code)]
    pub fn last_successful_build(&self) -> Option<&BuildRunSummary> {
        self.build_panel.last_successful_build.as_ref()
    }

    #[allow(dead_code)]
    pub fn build_log_buffer(&self) -> &BoundedLogBuffer {
        &self.build_panel.log_buffer
    }

    #[allow(dead_code)]
    pub fn build_trust_gate_pending(&self) -> Option<BuildActionKind> {
        self.build_panel.trust_gate_pending_action
    }

    #[allow(dead_code)]
    pub fn build_parallel_jobs(&self) -> usize {
        self.build_panel.parallel_jobs
    }

    #[allow(dead_code)]
    pub fn build_unsaved_policy(&self) -> UnsavedFilesPolicy {
        self.build_panel.unsaved_policy
    }

    // B-04 accessors (reusable by L-03 and integration tests)
    #[allow(dead_code)]
    pub fn build_diagnostics(&self) -> &DiagnosticCollection {
        &self.build_panel.diagnostics.collection
    }

    #[allow(dead_code)]
    pub fn selected_diagnostic_id(&self) -> Option<u64> {
        self.build_panel.diagnostics.selected_id
    }

    #[allow(dead_code)]
    pub fn has_pending_diagnostic_navigation(&self) -> bool {
        self.build_panel.diagnostics.pending_navigation.is_some()
    }

    // L-03 test inspection hooks
    #[cfg(test)]
    pub fn lsp_lifecycle_status(&self) -> &LspLifecycleStatus {
        &self.lsp_state.status
    }

    #[cfg(test)]
    pub fn lsp_status_bar_label(&self) -> String {
        self.lsp_state.status_bar_label()
    }

    #[cfg(test)]
    pub fn set_test_lsp_process_override(&mut self, config: Option<pinara_core::LspProcessConfig>) {
        self.lsp_state.test_process_override = config;
    }

    #[cfg(test)]
    pub fn build_diagnostic_count(&self) -> usize {
        self.build_panel.diagnostics.build_count()
    }

    #[cfg(test)]
    pub fn clangd_diagnostic_count(&self) -> usize {
        self.build_panel.diagnostics.clangd_count()
    }

    #[cfg(test)]
    pub fn filtered_diagnostic_count(&self) -> usize {
        self.build_panel.diagnostics.filtered_items().len()
    }

    #[cfg(test)]
    pub fn selected_tree_item_label(&self, cx: &App) -> Option<String> {
        self.tree_state
            .read(cx)
            .selected_item()
            .map(|item| item.label.to_string())
    }
}

impl Render for PinaraWorkbench {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.check_code_graph_session();
        self.sync_modal_editor_focus(window, cx);
        self.sync_active_outline(cx);
        self.sync_serial_view();
        if !cx.has_active_drag() {
            self.dragging_sidebar = false;
            self.dragging_inspection = false;
            self.dragging_bottom_panel = false;
            self.dragging_results_panel = false;
        }

        let (results_occupied_h, results_slot) = self.render_results_panel_slot(window, cx);
        let (sidebar_occupied_w, sidebar_slot) = self.render_sidebar_slot(window, cx);
        let activity_bar = self.render_activity_bar(cx);
        let (inspection_w, debug_inspection) =
            self.render_inspection_slot(sidebar_occupied_w, window, cx);
        // During a sidebar transition the caption can straddle both cards.
        let title_bar = div()
            .flex_shrink_0()
            .w_full()
            .pr((caption_width() - inspection_w).max(px(0.)))
            .child(self.render_title_bar(cx))
            .into_any_element();
        let pending_banner = self
            .render_pending_close_action(cx)
            .map(|banner| motion::enter_fade_slide("pending-close-banner-enter", 10., 160, banner));
        let doc_banner = self
            .render_document_banner(cx)
            .map(|b| motion::enter_fade_slide("doc-banner-enter", 10., 160, b));
        let draft_banner = self.render_exit_drafts(cx);
        let session_banner = self.render_session_failure(cx);
        let success_notice = self.render_success_notice(cx);
        let flash_warning = self.render_flash_warning(cx);
        let notices = self.render_notices(cx);
        let has_notices = success_notice.is_some()
            || !notices.is_empty()
            || flash_warning.is_some()
            || self.build_panel.trust_gate_pending_action.is_some()
            || pending_banner.is_some()
            || doc_banner.is_some()
            || draft_banner.is_some()
            || session_banner.is_some();
        let trust_banner = crate::panels::build_output::render_build_trust_gate(self, cx);
        let main_view = self.render_editor_area(window, cx);
        let editor_card =
            self.render_editor_card_shell(sidebar_occupied_w, title_bar, main_view, cx);
        let bottom_slot = self.render_bottom_panel_slot(results_occupied_h, window, cx);
        let status_bar_view = motion::collapsible_reveal(
            "workbench-status-bar",
            self.settings_ui.config.show_status_bar,
            window,
            cx,
            |_window, cx| self.render_status_bar(cx),
        );
        let settings_modal = render_settings_modal(self, window, cx);
        let git_modal = render_git_modal_dialog(self, window, cx);
        let workspace_trust_modal = render_workspace_trust_modal(self, window, cx);
        let bookmarks_modal = render_bookmarks_modal(self, window, cx);
        let selection_history_modal = render_selection_history_modal(self, window, cx);
        let probe_picker_modal = self.render_probe_picker_modal(cx);
        let flash_config = self.render_flash_config(cx);
        let stlink_maint_modal = self.render_stlink_maintenance_modal(cx);

        h_flex()
            .id("pinara-workbench")
            .key_context(if self.settings_ui.open {
                "PinaraModal PinaraSettings"
            } else if self.workbench_modal_open() {
                "PinaraModal"
            } else {
                "PinaraWorkbench"
            })
            .track_focus(&self.workbench_focus)
            .on_drop(cx.listener(Self::on_external_paths))
            .relative()
            .size_full()
            .on_action(cx.listener(commands::invoke))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    if this.dismiss_quick_open(window, cx) {
                        cx.stop_propagation();
                    } else if this.ssh.dialog.is_some() {
                        this.dismiss_ssh_dialog(window, cx);
                        cx.stop_propagation();
                    } else if this.workspace_trust_modal.is_some() {
                        this.dismiss_workspace_trust_modal(cx);
                        cx.stop_propagation();
                    } else if this.is_flash_config_open() {
                        this.close_flash_config(cx);
                        cx.stop_propagation();
                    } else if this.is_probe_picker_modal_open() {
                        this.dismiss_probe_picker_modal(cx);
                        cx.stop_propagation();
                    } else if this.is_stlink_maintenance_modal_open() {
                        this.close_stlink_maintenance_modal(cx);
                        cx.stop_propagation();
                    } else if this.editor_context.history_modal_open {
                        this.editor_context.history_modal_open = false;
                        cx.notify();
                        cx.stop_propagation();
                    } else if this.editor_context.bookmarks_modal_open {
                        this.editor_context.bookmarks_modal_open = false;
                        cx.notify();
                        cx.stop_propagation();
                    } else if this.git_panel.comparison.take().is_some() {
                        cx.notify();
                    } else if this.git_panel.modal.is_some() {
                        this.git_panel.modal = None;
                        cx.notify();
                        cx.stop_propagation();
                    } else if this.settings_ui.open {
                        if this.settings_ui.is_searching() {
                            this.settings_ui.clear_search(window, cx);
                            cx.notify();
                        } else {
                            this.close_settings_modal(window, cx);
                        }
                        cx.stop_propagation();
                    } else if (this.editor_bars.find_open || this.editor_bars.goto_open)
                        && this.close_editor_bars(window, cx)
                    {
                        cx.stop_propagation();
                    }
                }
            }))
            .on_action(cx.listener(Self::on_new_untitled_file))
            .on_action(cx.listener(Self::on_open_folder))
            .on_action(cx.listener(Self::on_open_file))
            .on_action(cx.listener(Self::on_save_file))
            .on_action(cx.listener(Self::on_save_as))
            .on_action(cx.listener(Self::on_save_all_files))
            .on_action(cx.listener(Self::on_reload_file))
            .on_action(cx.listener(Self::on_close_active_tab))
            .on_action(cx.listener(Self::on_next_tab))
            .on_action(cx.listener(Self::on_prev_tab))
            .on_action(cx.listener(Self::on_toggle_sidebar))
            .on_action(cx.listener(Self::on_toggle_bottom_panel))
            .on_action(cx.listener(Self::on_refresh_workspace))
            .on_action(cx.listener(Self::on_open_tool_settings))
            .on_action(cx.listener(Self::on_open_cmake_project))
            .on_action(cx.listener(Self::on_build_project))
            .on_action(cx.listener(Self::on_configure_and_build_project))
            .on_action(cx.listener(Self::on_rebuild_project))
            .on_action(cx.listener(Self::on_cancel_build))
            .on_action(cx.listener(Self::on_flash_and_run_project))
            .on_action(cx.listener(Self::on_debug_project))
            .on_action(cx.listener(Self::on_open_cubemx_ioc))
            .on_action(cx.listener(Self::on_open_problems_panel))
            .on_action(cx.listener(Self::on_next_diagnostic))
            .on_action(cx.listener(Self::on_prev_diagnostic))
            .on_action(cx.listener(Self::on_trigger_lsp_completion))
            .on_action(cx.listener(Self::on_trigger_lsp_hover))
            .on_action(cx.listener(Self::on_trigger_lsp_definition))
            .on_action(cx.listener(Self::on_find_references))
            .on_action(cx.listener(Self::on_show_call_hierarchy))
            .on_action(cx.listener(Self::on_open_code_graph))
            .on_action(cx.listener(Self::on_open_lsp_panel))
            .on_action(cx.listener(Self::on_restart_lsp_server))
            .on_action(cx.listener(Self::on_run_toolchain_probe))
            .on_action(cx.listener(Self::on_run_cancellable_demo))
            .on_action(cx.listener(Self::on_cancel_task))
            .on_action(cx.listener(Self::on_format_document))
            .on_action(cx.listener(Self::on_paste_as_plain_text))
            .on_action(cx.listener(Self::on_find_in_editor))
            .on_action(cx.listener(Self::on_replace_in_editor))
            .on_action(
                cx.listener(|wb, _: &ToggleBreakpoint, _, cx| wb.toggle_source_breakpoint(cx)),
            )
            .on_action(cx.listener(Self::on_go_to_line))
            .on_action(cx.listener(Self::on_open_git_panel))
            .on_action(cx.listener(Self::on_toggle_read_only))
            .on_action(cx.listener(|this, _: &ToggleTerminal, window, cx| {
                this.toggle_terminal_panel(window, cx);
            }))
            .on_action(cx.listener(|this, _: &NewTerminalTab, window, cx| {
                this.new_default_terminal_tab(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenSerialPanel, _, cx| {
                this.open_serial_panel(cx);
            }))
            .font_family(cx.theme().font_family.clone())
            .font_weight(ui::resolved_ui_font_weight(&self.settings_ui.config))
            .bg(cx.theme().title_bar)
            .text_color(cx.theme().foreground)
            .child(activity_bar)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(
                        v_flex()
                            .id("workbench-body-root")
                            .w_full()
                            .flex_1()
                            .min_h_0()
                            .pr(px(6.))
                            .pt(px(6.))
                            .on_drag_move::<ResultsPanelResizeDrag>(cx.listener(
                                |this, event: &DragMoveEvent<ResultsPanelResizeDrag>, _, cx| {
                                    let max_h = (event.bounds.size.height - px(180.))
                                        .max(px(MIN_RESULTS_PANEL_HEIGHT))
                                        .min(px(MAX_RESULTS_PANEL_HEIGHT));
                                    let next = (event.bounds.bottom() - event.event.position.y)
                                        .clamp(px(MIN_RESULTS_PANEL_HEIGHT), max_h);
                                    if (this.results_panel_height - next).abs() > px(0.5) {
                                        this.results_panel_height = next;
                                        cx.notify();
                                    }
                                },
                            ))
                            .child(
                                h_flex()
                                    .id("workbench-split-root")
                                    .relative()
                                    .w_full()
                                    .flex_1()
                                    .min_h_0()
                                    .on_drag_move::<SidebarResizeDrag>(cx.listener(
                                        |this, event: &DragMoveEvent<SidebarResizeDrag>, _, cx| {
                                            let reserve = if this.debug_inspection_open() {
                                                MIN_INSPECTION_WIDTH + INSPECTION_GAP
                                            } else {
                                                0.
                                            };
                                            let max_w = (event.bounds.size.width
                                                - px(280. + reserve))
                                            .max(px(MIN_SIDEBAR_WIDTH))
                                            .min(px(MAX_SIDEBAR_WIDTH));
                                            let next = (event.event.position.x
                                                - event.bounds.left())
                                            .clamp(px(MIN_SIDEBAR_WIDTH), max_w);
                                            if (this.sidebar_width - next).abs() > px(0.5) {
                                                this.sidebar_width = next;
                                                cx.notify();
                                            }
                                        },
                                    ))
                                    .on_drag_move::<InspectionResizeDrag>(cx.listener(
                                        move |this,
                                              event: &DragMoveEvent<InspectionResizeDrag>,
                                              _,
                                              cx| {
                                            let next = inspection_width_for(
                                                event.bounds.right()
                                                    - event.event.position.x
                                                    - px(INSPECTION_GAP),
                                                event.bounds.size.width - sidebar_occupied_w,
                                            );
                                            if (this.inspection_width - next).abs() > px(0.5) {
                                                this.inspection_width = next;
                                                cx.notify();
                                            }
                                        },
                                    ))
                                    .on_drag_move::<BottomPanelResizeDrag>(cx.listener(
                                        |this,
                                         event: &DragMoveEvent<BottomPanelResizeDrag>,
                                         _,
                                         cx| {
                                            let max_h = (event.bounds.size.height - px(160.))
                                                .max(px(MIN_BOTTOM_PANEL_HEIGHT))
                                                .min(px(MAX_BOTTOM_PANEL_HEIGHT));
                                            let next = (event.bounds.bottom()
                                                - event.event.position.y)
                                                .clamp(px(MIN_BOTTOM_PANEL_HEIGHT), max_h);
                                            if (this.bottom_panel_height - next).abs() > px(0.5) {
                                                this.bottom_panel_height = next;
                                                cx.notify();
                                            }
                                        },
                                    ))
                                    .children(sidebar_slot)
                                    .child(
                                        v_flex()
                                            .id("workbench-center-column")
                                            .flex_1()
                                            .min_w_0()
                                            .h_full()
                                            .min_h_0()
                                            .child(editor_card)
                                            .children(bottom_slot),
                                    )
                                    .children(debug_inspection)
                                    .when(cfg!(windows), |split| {
                                        split.child(
                                            div()
                                                .id("workbench-caption")
                                                .absolute()
                                                .top_0()
                                                .right_0()
                                                .w(caption_width())
                                                .child(
                                                    TitleBar::new()
                                                        .pl_0()
                                                        .h(px(TITLEBAR_HEIGHT_PX))
                                                        .border_b_0()
                                                        .bg(cx.theme().transparent),
                                                ),
                                        )
                                    }),
                            )
                            .children(results_slot),
                    )
                    .children(status_bar_view),
            )
            .children(settings_modal)
            .children(git_modal)
            .children(bookmarks_modal)
            .children(selection_history_modal)
            .children(flash_config)
            .children(stlink_maint_modal)
            .children(probe_picker_modal)
            .children(self.render_ssh_dialog(cx))
            .children(self.render_code_graph())
            .children(workspace_trust_modal)
            .children(self.render_quick_open(cx))
            .children(self.render_recent(cx))
            .when(has_notices, |root| {
                let bottom = px(if self.is_code_graph_open() { 104. } else { 40. });
                root.child(
                    v_flex()
                        .id("workbench-notices")
                        .max_h((window.viewport_size().height - bottom - px(24.)).max(px(100.)))
                        .overflow_y_scroll()
                        .absolute()
                        .right(px(16.))
                        .bottom(bottom)
                        .gap_2()
                        .items_end()
                        .children(notices)
                        .children(success_notice)
                        .children(flash_warning)
                        .children(pending_banner)
                        .children(draft_banner)
                        .children(session_banner)
                        .children(trust_banner)
                        .children(doc_banner),
                )
            })
    }
}

#[cfg(test)]
#[path = "../../../fixtures/arm_build.rs"]
mod arm_build;

#[cfg(test)]
mod tests {
    mod editor_settings;
    mod settings_write_guard;
    use super::*;
    use gpui_kit::component::input::{Redo, Undo};
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{EntityInputHandler as _, TestAppContext, VisualTestContext};
    use pinara_core::AppThemePreference;
    use pinara_core::DirectoryLoadState;
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};

    pub(super) fn unique_test_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("pinara-ui-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    fn test_config(dir: &Path) -> WorkbenchConfig {
        WorkbenchConfig {
            config_dir: Some(dir.join("config")),
            ..WorkbenchConfig::default()
        }
    }

    fn unique_test_c_file(tag: &str) -> (PathBuf, PathBuf) {
        let dir = unique_test_dir(tag);
        let file = dir.join("test_stm32.c");
        let initial = "/* Pinara P0 测试 */\r\nint main(void) {\r\n    return 0;\r\n}\r\n";
        std::fs::write(&file, initial.as_bytes()).expect("write seed C file");
        (dir, file)
    }

    pub(super) fn pump_until(
        cx: &mut VisualTestContext,
        max_iters: usize,
        mut pred: impl FnMut(&mut VisualTestContext) -> bool,
    ) {
        let budget = max_iters.max(600);
        for _ in 0..budget {
            cx.run_until_parked();
            if pred(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        panic!("timed out waiting for async UI condition");
    }

    // The first-open prompt owns keyboard focus until dismissed, even in restricted mode.
    fn dismiss_initial_trust_prompt(
        workbench: &gpui_kit::Entity<PinaraWorkbench>,
        vcx: &mut VisualTestContext,
    ) {
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.is_workspace_trust_modal_open())
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.dismiss_workspace_trust_modal(cx));
            window.render_frame(cx);
        });
    }

    #[gpui_kit::test]
    fn startup_workspace_restores_last_successful_switch(cx: &mut TestAppContext) {
        use crate::{resolve_startup_targets, track_open_workspace};
        use pinara_engine::persistence::WorkspaceSessionStore;

        cx.background_executor.allow_parking();
        let dir = unique_test_dir("startup-workspace");
        let state_dir = dir.join("state");
        let session = WorkspaceSessionStore::new(state_dir.clone());
        let first = dir.join("firmware");
        let second = dir.join("工程 B");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        // A terminal shell would hold its working directory open on Windows.
        let config_dir = dir.join("config");
        std::fs::create_dir(&config_dir).unwrap();
        std::fs::write(
            config_dir.join("settings.toml"),
            "show_bottom_panel_on_startup = false\n",
        )
        .unwrap();
        let missing = dir.join("missing");
        assert_eq!(resolve_startup_targets(None, &session), (None, None));

        let (wb, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            track_open_workspace(&cx.entity(), session.clone(), cx);
            PinaraWorkbench::new_with_config(
                EngineRuntime::new().unwrap(),
                Some(first.clone()),
                None,
                WorkbenchConfig {
                    config_dir: Some(config_dir),
                    auto_probe_tools_on_startup: false,
                    ..WorkbenchConfig::default()
                },
                window,
                cx,
            )
        });
        pump_until(vcx, 600, |_| {
            session.load().unwrap().as_ref() == Some(&first)
        });
        VisualTestContext::update(vcx, |window, cx| {
            wb.update(cx, |wb, cx| wb.open_folder(second.clone(), window, cx));
        });
        pump_until(vcx, 600, |_| {
            session.load().unwrap().as_ref() == Some(&second)
        });
        VisualTestContext::update(vcx, |window, cx| {
            wb.update(cx, |wb, cx| wb.open_folder(missing, window, cx));
        });
        pump_until(vcx, 600, |vcx| {
            wb.read_with(vcx, |wb, _| wb.status_notice.starts_with("打开目录失败"))
        });
        VisualTestContext::update(vcx, |window, cx| {
            wb.update(cx, |wb, cx| wb.finalize_window_close(window, cx));
        });
        drop(wb);
        cx.run_until_parked();

        let restart = WorkspaceSessionStore::new(state_dir);
        assert_eq!(
            resolve_startup_targets(None, &restart),
            (Some(second.clone()), None)
        );
        assert_eq!(
            resolve_startup_targets(Some(first.clone()), &restart),
            (Some(first.clone()), None)
        );
        let file = first.join("main.c");
        std::fs::write(&file, b"").unwrap();
        assert_eq!(
            resolve_startup_targets(Some(file.clone()), &restart),
            (Some(first), Some(file))
        );
        std::fs::remove_dir(second).unwrap();
        assert_eq!(resolve_startup_targets(None, &restart), (None, None));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui_kit::test]
    fn markdown_preview_renders_unsaved_editor_text(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;

        cx.background_executor.allow_parking();
        let dir = unique_test_dir("markdown-preview");
        let path = dir.join("README.MD");
        std::fs::write(&path, "# Original\n").unwrap();
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            PinaraWorkbench::new_with_config(
                EngineRuntime::new().unwrap(),
                None,
                Some(path.clone()),
                WorkbenchConfig {
                    config_dir: Some(dir.join("config")),
                    auto_probe_tools_on_startup: false,
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        pump_until(vcx, 200, |cx| {
            workbench.read_with(cx, |wb, _| wb.open_tab_count() == 1)
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
            window.click("crumb-markdown-preview", cx);
        });
        vcx.run_until_parked();
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
            workbench.update(cx, |wb, cx| {
                assert!(!wb.active_tab().unwrap().meta.is_dirty());
                wb.editor_adapter().apply_formatted_text(
                    "```rust\nlet changed = true;\n```\n".into(),
                    window,
                    cx,
                );
            });
        });
        vcx.run_until_parked();
        VisualTestContext::update(vcx, |window, cx| window.render_frame(cx));
        vcx.run_until_parked();
        vcx.executor().advance_clock(Duration::from_millis(100));
        vcx.run_until_parked();
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
            window.click("md-code-1-copy", cx);
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("let changed = true;")
            );
            window.click("crumb-markdown-preview", cx);
        });
        vcx.run_until_parked();
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("md-code-1-copy").is_none());
        });
        assert_eq!(std::fs::read_to_string(path).unwrap(), "# Original\n");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui_kit::test]
    fn format_on_save_finishes_for_both_tabs(cx: &mut TestAppContext) {
        assert_format_on_save_fixture(cx, "uppercase");
    }

    #[gpui_kit::test]
    fn format_on_save_silent_formatter_preserves_editor_and_file(cx: &mut TestAppContext) {
        assert_format_on_save_fixture(cx, "silent");
    }

    fn assert_format_on_save_fixture(cx: &mut TestAppContext, mode: &str) {
        cx.background_executor.allow_parking();
        let dir = unique_test_dir("concurrent-format-saves");
        let paths = [dir.join("one.c"), dir.join("two.c")];
        for path in &paths {
            std::fs::write(path, "original\n").unwrap();
        }
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            PinaraWorkbench::new_with_config(
                EngineRuntime::new().unwrap(),
                None,
                Some(paths[0].clone()),
                WorkbenchConfig {
                    config_dir: Some(dir.join("config")),
                    auto_probe_tools_on_startup: false,
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.open_tab_count() == 1)
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.open_path(paths[1].clone(), window, cx));
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.open_tab_count() == 2)
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                for path in &paths {
                    let id = wb.tab_strip.find_by_path(path).unwrap();
                    wb.tabs[&id].editor.apply_formatted_text(
                        format!("saved {}\n", path.file_stem().unwrap().to_str().unwrap()),
                        window,
                        cx,
                    );
                }
            });
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.settings_ui.config.format_on_save = true;
                let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/format");
                #[cfg(windows)]
                let command = format!(
                    r#"powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "{}" {mode}"#,
                    fixtures.join("formatter.ps1").display(),
                );
                #[cfg(not(windows))]
                let command = format!(
                    r#"/bin/sh "{}" {mode}"#,
                    fixtures.join("formatter.sh").display(),
                );
                wb.settings_ui
                    .config
                    .format_commands
                    .insert("c".into(), command);
                for path in &paths {
                    let id = wb.tab_strip.find_by_path(path).unwrap();
                    wb.activate_tab(id, window, cx);
                    wb.save_current(window, cx);
                    assert!(wb.format_tasks.contains_key(&id));
                }
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.format_tasks.is_empty() && wb.tabs.values().all(|tab| !tab.meta.is_dirty())
            })
        });
        for path in &paths {
            let input = format!("saved {}\n", path.file_stem().unwrap().to_str().unwrap());
            let expected = if mode == "uppercase" {
                input.to_uppercase()
            } else {
                input
            };
            assert_eq!(std::fs::read_to_string(path).unwrap(), expected);
            workbench.read_with(vcx, |wb, cx| {
                let id = wb.tab_strip.find_by_path(path).unwrap();
                assert_eq!(
                    wb.tabs[&id].editor.entity().read(cx).text().to_string(),
                    expected
                );
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui_kit::test]
    fn tab_completes_keywords_and_preserves_indentation(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        let dir = unique_test_dir("tab-completion");
        let runtime = EngineRuntime::new().unwrap();
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                None,
                None,
                WorkbenchConfig {
                    config_dir: Some(dir.join("config")),
                    auto_probe_tools_on_startup: false,
                    ..test_config(&dir)
                },
                window,
                cx,
            )
        });
        let editor = VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.new_untitled_tab(window, cx);
                let editor = wb.editor_adapter().entity().clone();
                editor.update(cx, |state, cx| state.focus(window, cx));
                editor
            })
        });

        // 1) Typing `ret` immediately predicts gray suffix `urn` inline without opening popup menu.
        vcx.simulate_keystrokes("r e t");
        VisualTestContext::update(vcx, |window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            let wb = workbench.read(cx);
            assert_eq!(
                wb.editor_adapter().inline_prediction_suffix(window, cx),
                Some("urn".to_string())
            );
            assert!(!editor.read(cx).completion_menu_state().open);
        });
        vcx.simulate_keystrokes("tab");
        assert_eq!(
            editor.read_with(vcx, |state, _| state.text().to_string()),
            "return"
        );
        VisualTestContext::update(vcx, |window, cx| {
            assert_eq!(
                workbench
                    .read(cx)
                    .editor_adapter()
                    .inline_prediction_suffix(window, cx),
                None
            );
        });

        // 2) Line start / indentation has no prediction and indents normally.
        vcx.simulate_keystrokes("enter tab");
        assert_eq!(
            editor.read_with(vcx, |state, _| state.text().to_string()),
            "return\n    "
        );

        // 3) Multiple matches (`const`, `constexpr`, `continue`): inline gray prediction shows
        //    immediately after typing `con` (no popup), `Down` / `Up` cycle the gray suffix,
        //    and a single `Tab` completes the currently predicted option.
        vcx.simulate_keystrokes("c o n");
        VisualTestContext::update(vcx, |window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            let wb = workbench.read(cx);
            assert!(!editor.read(cx).completion_menu_state().open);
            assert_eq!(
                wb.editor_adapter().inline_prediction_candidates(window, cx),
                vec!["const", "constexpr", "continue"]
            );
            assert_eq!(
                wb.editor_adapter().inline_prediction_suffix(window, cx),
                Some("st".to_string())
            );
        });
        vcx.simulate_keystrokes("down");
        VisualTestContext::update(vcx, |window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            assert_eq!(
                workbench
                    .read(cx)
                    .editor_adapter()
                    .inline_prediction_suffix(window, cx),
                Some("stexpr".to_string())
            );
        });
        vcx.simulate_keystrokes("down");
        VisualTestContext::update(vcx, |window, cx| {
            assert_eq!(
                workbench
                    .read(cx)
                    .editor_adapter()
                    .inline_prediction_suffix(window, cx),
                Some("tinue".to_string())
            );
        });
        vcx.simulate_keystrokes("up");
        VisualTestContext::update(vcx, |window, cx| {
            assert_eq!(
                workbench
                    .read(cx)
                    .editor_adapter()
                    .inline_prediction_suffix(window, cx),
                Some("stexpr".to_string())
            );
        });
        vcx.simulate_keystrokes("tab");
        assert_eq!(
            editor.read_with(vcx, |state, _| state.text().to_string()),
            "return\n    constexpr"
        );

        // 4) In-buffer identifiers & `Escape` dismissal: typing an earlier identifier prefix
        //    predicts its suffix; pressing `Escape` dismisses the gray text so `Tab` indents.
        vcx.simulate_keystrokes(" space s y s _ c l k _ h z enter s y s");
        VisualTestContext::update(vcx, |window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            assert_eq!(
                workbench
                    .read(cx)
                    .editor_adapter()
                    .inline_prediction_suffix(window, cx),
                Some("_clk_hz".to_string())
            );
        });
        vcx.simulate_keystrokes("tab");
        assert!(
            editor
                .read_with(vcx, |state, _| state.text().to_string())
                .ends_with("    sys_clk_hz")
        );

        vcx.simulate_keystrokes("enter c o n");
        VisualTestContext::update(vcx, |window, cx| {
            assert_eq!(
                workbench
                    .read(cx)
                    .editor_adapter()
                    .inline_prediction_suffix(window, cx),
                Some("st".to_string())
            );
        });
        vcx.simulate_keystrokes("escape");
        VisualTestContext::update(vcx, |window, cx| {
            assert_eq!(
                workbench
                    .read(cx)
                    .editor_adapter()
                    .inline_prediction_suffix(window, cx),
                None
            );
        });
        let before_escaped_tab = editor.read_with(vcx, |state, _| state.text().to_string());
        vcx.simulate_keystrokes("tab");
        let after_escaped_tab = editor.read_with(vcx, |state, _| state.text().to_string());
        assert_ne!(after_escaped_tab, before_escaped_tab);
        assert!(
            !after_escaped_tab.ends_with("const"),
            "after Escape dismissal, Tab must indent rather than accept const: {after_escaped_tab:?}"
        );

        // 5) Mid-line prediction inside parens (`if (con|)`) draws cleanly and completes on Tab.
        vcx.simulate_keystrokes("enter i f space ( c o n");
        VisualTestContext::update(vcx, |window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            assert_eq!(
                workbench
                    .read(cx)
                    .editor_adapter()
                    .inline_prediction_suffix(window, cx),
                Some("st".to_string())
            );
        });
        vcx.simulate_keystrokes("tab");
        assert!(
            editor
                .read_with(vcx, |state, _| state.text().to_string())
                .ends_with("if (const)")
        );

        // 6) Non-empty selection preserves block indentation on Tab.
        VisualTestContext::update(vcx, |_window, cx| {
            editor.update(cx, |state, cx| state.set_selected_range(0..6, cx));
        });
        vcx.simulate_keystrokes("tab");
        assert!(editor.read_with(vcx, |state, _| {
            state.text().to_string().starts_with("    return")
        }));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui_kit::test]
    fn open_chinese_ime_crlf_undo_repeated_save_and_reopen(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_shortcuts(cx);
        });

        let (dir, file) = unique_test_c_file("full-flow");
        let runtime = EngineRuntime::new().expect("engine runtime");

        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                None,
                Some(file.clone()),
                test_config(&dir),
                window,
                cx,
            )
        });

        // 1. Wait for background non-blocking load
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.document_meta().is_some())
        });

        workbench.read_with(vcx, |wb, cx| {
            let meta = wb.document_meta().expect("loaded");
            assert_eq!(meta.line_ending, LineEnding::CrLf);
            assert!(!meta.is_dirty());
            assert!(
                wb.editor_adapter()
                    .snapshot_text(cx)
                    .contains("Pinara P0 测试")
            );
        });

        // 2. Test Chinese IME composition (preedit mark -> replace -> commit) + emoji + newline
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.editor_adapter_mut().set_highlight_rows(vec![1], cx);
                let editor = wb.editor_adapter().entity().clone();
                editor.update(cx, |state, cx| {
                    state.focus(window, cx);
                    let end = state.text().len();
                    state.set_selected_range(end..end, cx);
                    state.replace_and_mark_text_in_range(None, "zhongwen", None, window, cx);
                    state.replace_text_in_range(None, "// 中文输入法验证 😀", window, cx);
                });
            });
        });
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();

        let text_after_ime = workbench.read_with(vcx, |wb, cx| {
            assert!(wb.document_meta().unwrap().is_dirty());
            wb.editor_adapter().snapshot_text(cx)
        });
        assert!(text_after_ime.contains("// 中文输入法验证 😀\n"));

        // 3. Test Undo & Redo
        VisualTestContext::update(vcx, |window, cx| {
            window.dispatch_action(Box::new(Undo), cx);
        });
        vcx.run_until_parked();
        let text_after_undo =
            workbench.read_with(vcx, |wb, cx| wb.editor_adapter().snapshot_text(cx));
        assert_ne!(text_after_undo, text_after_ime, "Undo must revert edit");

        VisualTestContext::update(vcx, |window, cx| {
            window.dispatch_action(Box::new(Redo), cx);
        });
        vcx.run_until_parked();
        let text_after_redo =
            workbench.read_with(vcx, |wb, cx| wb.editor_adapter().snapshot_text(cx));
        assert_eq!(text_after_redo, text_after_ime, "Redo must restore edit");

        // 4. First Save
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.save_current(window, cx));
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.document_meta()
                    .is_some_and(|m| !m.is_dirty() && m.saved_version > 0)
            })
        });

        // 5. Second edit + Repeated Save
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let editor = wb.editor_adapter().entity().clone();
                editor.update(cx, |state, cx| {
                    let end = state.text().len();
                    state.set_selected_range(end..end, cx);
                    state.replace_text_in_range(None, "// 第二次保存验证\n", window, cx);
                });
            });
        });
        vcx.run_until_parked();
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.save_current(window, cx));
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.document_meta()
                    .is_some_and(|m| !m.is_dirty() && m.saved_version >= 2)
            })
        });

        // Reload must keep the dirty buffer until confirmed. Save normalizes that buffer in one undoable edit.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.settings_ui.config.trim_trailing_whitespace = true;
                wb.settings_ui.config.insert_final_newline = true;
                wb.editor_adapter().entity().update(cx, |ed, cx| {
                    let end = ed.text().len();
                    ed.set_selected_range(end..end, cx);
                    ed.replace_text_in_range(None, "// end  ", window, cx);
                });
            });
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.reopen_last_or_reload(window, cx);
                assert!(matches!(
                    wb.document_banner(),
                    Some(DocumentBanner::DirtyReopenEncoding { .. })
                ));
                assert!(wb.editor_adapter().snapshot_text(cx).ends_with("// end  "));
                wb.dismiss_document_banner(cx);
                wb.save_current(window, cx);
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| !wb.document_meta().unwrap().is_dirty())
        });
        workbench.read_with(vcx, |wb, cx| {
            let saved = wb.editor_adapter().snapshot_text(cx);
            assert!(saved.ends_with("// end\n"));
            assert_eq!(
                saved,
                std::fs::read_to_string(&file)
                    .unwrap()
                    .replace("\r\n", "\n")
            );
        });
        VisualTestContext::update(vcx, |window, cx| window.dispatch_action(Box::new(Undo), cx));
        vcx.run_until_parked();
        workbench.read_with(vcx, |wb, cx| {
            assert!(wb.editor_adapter().snapshot_text(cx).ends_with("// end  "))
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.save_current(window, cx))
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| !wb.document_meta().unwrap().is_dirty())
        });

        // 6. Verify disk bytes are pure CRLF UTF-8
        let raw_bytes = std::fs::read(&file).expect("read saved C file");
        let raw_text = std::str::from_utf8(&raw_bytes).expect("saved file must be valid UTF-8");
        assert!(raw_text.contains("// 中文输入法验证 😀\r\n"));
        assert!(raw_text.contains("// 第二次保存验证\r\n"));
        assert!(
            !raw_text.replace("\r\n", "").contains('\n'),
            "disk file must remain pure CRLF"
        );

        // 7. Close clean document and reopen from disk
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.close_document(window, cx));
        });
        vcx.run_until_parked();
        workbench.read_with(vcx, |wb, _| {
            assert!(wb.document_meta().is_none());
            assert_eq!(wb.open_tab_count(), 0);
        });

        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.reopen_last_or_reload(window, cx));
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.document_meta().is_some())
        });

        workbench.read_with(vcx, |wb, cx| {
            let meta = wb.document_meta().expect("reopened");
            assert_eq!(meta.line_ending, LineEnding::CrLf);
            assert!(!meta.is_dirty());
            let reopened = wb.editor_adapter().snapshot_text(cx);
            assert!(reopened.contains("// 中文输入法验证 😀"));
            assert!(reopened.contains("// 第二次保存验证"));
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui_kit::test]
    fn tree_mutation_delete_confirms_and_preserves_descendant_buffers(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        let root = unique_test_dir("tree-delete");
        let source_dir = root.join("source");
        std::fs::create_dir_all(&source_dir).unwrap();
        let dirty_path = source_dir.join("dirty.c");
        let clean_path = source_dir.join("clean.c");
        let sibling_path = root.join("sibling.c");
        for path in [&dirty_path, &clean_path, &sibling_path] {
            std::fs::write(path, "int original;\n").unwrap();
        }
        let state_dir = unique_test_dir("tree-delete-state");
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            PinaraWorkbench::new_with_config(
                EngineRuntime::new().unwrap(),
                Some(root.clone()),
                Some(dirty_path.clone()),
                WorkbenchConfig {
                    config_dir: Some(state_dir.join("config")),
                    auto_probe_tools_on_startup: false,
                    ..WorkbenchConfig::default()
                },
                window,
                cx,
            )
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.open_tab_count() == 1)
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.settings_ui.config.auto_save = pinara_core::AutoSaveMode::Off;
                wb.open_path(clean_path.clone(), window, cx);
                wb.open_path(sibling_path.clone(), window, cx);
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.open_tab_count() == 3)
        });
        let dirty_id =
            workbench.read_with(vcx, |wb, _| wb.tab_strip.find_by_path(&dirty_path).unwrap());
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.tabs[&dirty_id].editor.entity().update(cx, |state, cx| {
                    state.replace_text_in_range(None, "// unsaved\n", window, cx);
                });
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.tabs[&dirty_id].meta.is_dirty())
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.settings_ui.config.confirm_close_dirty = false;
                wb.delete_tree_entry(source_dir.clone(), window, cx);
                assert!(matches!(
                    wb.pending_close,
                    Some(PendingCloseAction::Delete { .. })
                ));
                assert!(dirty_path.exists());
                wb.cancel_pending_close(cx);
                assert!(dirty_path.exists());
                wb.delete_tree_entry(source_dir.clone(), window, cx);
            });
            window.draw(cx).clear(cx);
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.confirm_delete_tree_entry(window, cx);
                wb.save_document(dirty_id, false, window, cx);
                assert!(!wb.tabs[&dirty_id].is_saving);
                assert!(
                    wb.status_notice
                        == pinara_core::tr!(
                            "workbench.interaction.status_save_blocked_path_mutating"
                        )
                );
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.tree_mutation_paths.is_empty())
                && !source_dir.exists()
        });
        workbench.read_with(vcx, |wb, cx| {
            assert_eq!(wb.open_tab_count(), 3);
            for path in [&dirty_path, &clean_path] {
                let id = wb.tab_strip.find_by_path(path).unwrap();
                assert!(wb.tabs[&id].meta.is_dirty());
                assert_eq!(
                    wb.tabs[&id].meta.external_change_kind,
                    ExternalChangeKind::DeletedOrRenamed
                );
            }
            assert!(
                wb.tabs[&dirty_id]
                    .editor
                    .snapshot_text(cx)
                    .contains("// unsaved")
            );
            let sibling_id = wb.tab_strip.find_by_path(&sibling_path).unwrap();
            assert!(!wb.tabs[&sibling_id].meta.is_dirty());
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.request_close_tab(dirty_id, window, cx);
                assert!(matches!(
                    wb.pending_close,
                    Some(PendingCloseAction::Close(_))
                ));
                wb.cancel_pending_close(cx);
            });
        });
        let saved_path = root.join("rescued.c");
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.save_document_as(
                    dirty_id,
                    SaveAsOptions {
                        target_path: saved_path.clone(),
                        encoding: None,
                        line_ending: None,
                        close_after_save: false,
                    },
                    window,
                    cx,
                );
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| !wb.tabs[&dirty_id].meta.is_dirty())
        });
        assert!(
            std::fs::read_to_string(&saved_path)
                .unwrap()
                .contains("// unsaved")
        );
        assert!(sibling_path.exists());
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.delete_tree_entry(sibling_path.clone(), window, cx);
                wb.workspace_epoch = WorkspaceEpoch(wb.workspace_epoch.0 + 1);
                wb.confirm_delete_tree_entry(window, cx);
                assert!(sibling_path.exists());
            });
        });
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(state_dir);
    }

    #[gpui_kit::test]
    fn tree_mutation_rename_updates_dirty_children_and_file_identity(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        let root = unique_test_dir("tree-rename");
        let source_dir = root.join("source");
        std::fs::create_dir_all(&source_dir).unwrap();
        let dirty_path = source_dir.join("dirty.c");
        let clean_path = source_dir.join("clean.c");
        for path in [&dirty_path, &clean_path] {
            std::fs::write(path, "int original;\n").unwrap();
        }
        let state_dir = unique_test_dir("tree-rename-state");
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            PinaraWorkbench::new_with_config(
                EngineRuntime::new().unwrap(),
                Some(root.clone()),
                Some(dirty_path.clone()),
                WorkbenchConfig {
                    config_dir: Some(state_dir.join("config")),
                    auto_probe_tools_on_startup: false,
                    ..WorkbenchConfig::default()
                },
                window,
                cx,
            )
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.open_tab_count() == 1)
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.open_path(clean_path.clone(), window, cx);
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.open_tab_count() == 2)
        });
        let (dirty_id, clean_id) = workbench.read_with(vcx, |wb, _| {
            (
                wb.tab_strip.find_by_path(&dirty_path).unwrap(),
                wb.tab_strip.find_by_path(&clean_path).unwrap(),
            )
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.tabs[&dirty_id].editor.entity().update(cx, |state, cx| {
                    state.replace_text_in_range(None, "// keep edit\n", window, cx);
                });
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.tabs[&dirty_id].meta.is_dirty())
        });
        let moved_dir = root.join("moved");
        let moved_dirty = moved_dir.join("dirty.c");
        let moved_clean = moved_dir.join("clean.c");
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.begin_rename_entry(source_dir.clone(), true, window, cx);
                wb.new_entry_input
                    .update(cx, |input, cx| input.set_value("moved", window, cx));
                wb.commit_new_entry(window, cx);
                wb.save_document(dirty_id, false, window, cx);
                assert!(!wb.tabs[&dirty_id].is_saving);
                assert!(
                    wb.status_notice
                        == pinara_core::tr!(
                            "workbench.interaction.status_save_blocked_path_mutating"
                        )
                );
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.tabs[&dirty_id].meta.path == moved_dirty)
        });
        workbench.read_with(vcx, |wb, cx| {
            assert_eq!(wb.tab_strip.find_by_path(&moved_dirty), Some(dirty_id));
            assert!(wb.tab_strip.find_by_path(&dirty_path).is_none());
            assert_eq!(
                wb.tabs[&dirty_id].meta.path_key,
                FilePathKey::from_path(&moved_dirty)
            );
            assert!(wb.tabs[&dirty_id].meta.is_dirty());
            assert!(
                wb.tabs[&dirty_id]
                    .editor
                    .snapshot_text(cx)
                    .contains("// keep edit")
            );
            assert_eq!(wb.tabs[&clean_id].meta.path, moved_clean);
            assert!(!wb.tabs[&clean_id].meta.is_dirty());
        });
        assert!(!source_dir.exists());
        std::fs::create_dir_all(&source_dir).unwrap();
        std::fs::write(&dirty_path, "old path replacement\n").unwrap();
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.save_document(dirty_id, false, window, cx);
                wb.begin_rename_entry(moved_clean.clone(), false, window, cx);
                wb.new_entry_input
                    .update(cx, |input, cx| input.set_value("renamed.cpp", window, cx));
                wb.commit_new_entry(window, cx);
                assert!(
                    wb.new_entry.is_some(),
                    "rename must wait for the active save"
                );
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| !wb.tabs[&dirty_id].is_saving)
        });
        assert!(
            std::fs::read_to_string(&moved_dirty)
                .unwrap()
                .contains("// keep edit")
        );
        assert_eq!(
            std::fs::read_to_string(&dirty_path).unwrap(),
            "old path replacement\n"
        );
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.commit_new_entry(window, cx));
        });
        let renamed_clean = moved_dir.join("renamed.cpp");
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.tabs[&clean_id].meta.path == renamed_clean)
        });
        std::fs::write(&renamed_clean, "int external_update;\n").unwrap();
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, cx| {
                wb.tabs[&clean_id]
                    .editor
                    .snapshot_text(cx)
                    .contains("external_update")
            })
        });
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.tab_strip.find_by_path(&renamed_clean), Some(clean_id));
            assert_eq!(
                wb.tabs[&clean_id].meta.path_key,
                FilePathKey::from_path(&renamed_clean)
            );
            assert!(!wb.tabs[&clean_id].meta.is_dirty());
        });
        VisualTestContext::update(vcx, |window, cx| window.draw(cx).clear(cx));
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(state_dir);
    }

    #[gpui_kit::test]
    fn workspace_file_tree_lazy_load_multi_tab_isolation_dedup_and_dirty_close_guard(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_shortcuts(cx);
        });

        // Build a realistic multi-directory STM32-style workspace with Chinese & space path
        let root = unique_test_dir("stm32 多标签 工程");
        let core_src = root.join("Core").join("Src");
        let core_inc = root.join("Core").join("Inc");
        let boot_dir = root.join("boot");
        std::fs::create_dir_all(&core_src).unwrap();
        std::fs::create_dir_all(&core_inc).unwrap();
        std::fs::create_dir_all(&boot_dir).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();

        let main_c = core_src.join("main.c");
        let app_h = core_inc.join("app.h");
        let boot_main_c = boot_dir.join("main.c");
        let cmake_file = root.join("CMakeLists.txt");

        std::fs::write(&cmake_file, b"cmake_minimum_required(VERSION 3.22)\r\n").unwrap();
        std::fs::write(
            &main_c,
            "/* App 主程序 */\r\nint main(void) { return 0; }\r\n",
        )
        .unwrap();
        std::fs::write(&app_h, "#pragma once\n#define LED_PIN 5\n").unwrap();
        std::fs::write(
            &boot_main_c,
            "/* Boot 入口 */\r\nint boot_entry(void) { return 1; }\r\n",
        )
        .unwrap();

        let runtime = EngineRuntime::new().expect("engine runtime");
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                Some(root.clone()),
                None,
                test_config(&root),
                window,
                cx,
            )
        });

        // 1. Wait for root workspace tree to load
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.workspace_tree().is_some_and(|ws| {
                    matches!(ws.root.load_state, DirectoryLoadState::Loaded { .. })
                })
            })
        });
        dismiss_initial_trust_prompt(&workbench, vcx);

        let (norm_root, core_dir_path) = workbench.read_with(vcx, |wb, _| {
            let ws = wb.workspace_tree().expect("workspace");
            assert!(ws.markers.has_cmake_lists);
            let names: Vec<&str> = ws.root.children.iter().map(|c| c.name.as_str()).collect();
            assert_eq!(names, vec!["boot", "Core", "CMakeLists.txt"]);
            // Core must start unloaded (lazy expansion)
            let core = ws.root.children.iter().find(|c| c.name == "Core").unwrap();
            assert_eq!(core.load_state, DirectoryLoadState::Unloaded);
            (ws.root_path.clone(), core.path.clone())
        });

        // 2. Lazily expand Core -> verify Src & Inc load on demand
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.expand_directory_in_tree(&core_dir_path, window, cx);
            });
        });
        let core_key = FilePathKey::from_path(&core_dir_path);
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.workspace_tree()
                    .and_then(|ws| ws.find_node(&core_key))
                    .is_some_and(|n| matches!(n.load_state, DirectoryLoadState::Loaded { .. }))
            })
        });
        workbench.read_with(vcx, |wb, _| {
            let core = wb.workspace_tree().unwrap().find_node(&core_key).unwrap();
            let sub_names: Vec<&str> = core.children.iter().map(|c| c.name.as_str()).collect();
            assert_eq!(sub_names, vec!["Inc", "Src"]);
        });

        // 3. Open 3 files in multi-tab editor
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.open_path(main_c.clone(), window, cx);
                wb.open_path(app_h.clone(), window, cx);
                wb.open_path(boot_main_c.clone(), window, cx);
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.open_tab_count() == 3)
        });
        // Exercise real GPUI layout & paint across Tree + Resizable + TabBar + Editor + StatusBar
        VisualTestContext::update(vcx, |window, cx| {
            window.draw(cx).clear(cx);
        });

        // Verify duplicate filenames (`main.c`) are disambiguated
        let labels = workbench.read_with(vcx, |wb, _| wb.tab_display_labels());
        let label_texts: Vec<&str> = labels.iter().map(|(_, s)| s.as_str()).collect();
        assert!(label_texts.iter().any(|l| l.ends_with("Src/main.c")));
        assert!(label_texts.iter().any(|l| l.ends_with("boot/main.c")));
        assert!(label_texts.contains(&"app.h"));

        let main_tab_id = labels
            .iter()
            .find(|(_, s)| s.ends_with("Src/main.c"))
            .unwrap()
            .0;
        let app_tab_id = labels.iter().find(|(_, s)| s == "app.h").unwrap().0;

        // 4. Reopening main_c with forward slashes must deduplicate and activate existing tab
        let main_c_slashes = PathBuf::from(main_c.to_string_lossy().replace('\\', "/"));
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.open_path(main_c_slashes, window, cx);
            });
        });
        vcx.run_until_parked();
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.open_tab_count(), 3, "must not open duplicate tab");
            assert_eq!(wb.active_tab_id(), Some(main_tab_id));
        });

        // 5. Edit tab 1 (main.c), switch to tab 2 (app.h), edit tab 2, switch back -> buffers & undo isolated
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let editor = wb.editor_adapter().entity().clone();
                editor.update(cx, |state, cx| {
                    state.focus(window, cx);
                    let end = state.text().len();
                    state.set_selected_range(end..end, cx);
                    state.replace_text_in_range(None, "// main_edit_1\n", window, cx);
                });
            });
        });
        vcx.run_until_parked();

        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.activate_tab(app_tab_id, window, cx);
            });
        });
        vcx.run_until_parked();

        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let editor = wb.editor_adapter().entity().clone();
                editor.update(cx, |state, cx| {
                    state.focus(window, cx);
                    let end = state.text().len();
                    state.set_selected_range(end..end, cx);
                    state.replace_text_in_range(None, "#define UART_BAUD 115200\n", window, cx);
                });
            });
        });
        vcx.run_until_parked();

        // Save main_tab_id in background while app_tab_id stays active!
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.save_document(main_tab_id, false, window, cx);
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.tab_meta(main_tab_id)
                    .is_some_and(|m| !m.is_dirty() && m.saved_version > 0)
            })
        });

        workbench.read_with(vcx, |wb, cx| {
            assert_eq!(wb.active_tab_id(), Some(app_tab_id));
            assert!(wb.tab_meta(app_tab_id).unwrap().is_dirty());
            assert!(wb.editor_adapter().snapshot_text(cx).contains("UART_BAUD"));
        });
        let main_on_disk = std::fs::read_to_string(&main_c).unwrap();
        assert!(main_on_disk.contains("// main_edit_1\r\n"));

        // 6. Verify per-tab Undo isolation: Undo on app.h reverts only app.h, leaving main.c untouched
        VisualTestContext::update(vcx, |window, cx| {
            window.dispatch_action(Box::new(Undo), cx);
        });
        vcx.run_until_parked();
        workbench.read_with(vcx, |wb, cx| {
            assert!(!wb.editor_adapter().snapshot_text(cx).contains("UART_BAUD"));
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.dispatch_action(Box::new(Redo), cx);
        });
        vcx.run_until_parked();
        workbench.read_with(vcx, |wb, cx| {
            assert!(wb.editor_adapter().snapshot_text(cx).contains("UART_BAUD"));
        });

        // 7. Attempting to close dirty app.h must NOT silently discard changes
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.request_close_tab(app_tab_id, window, cx);
            });
        });
        vcx.run_until_parked();
        workbench.read_with(vcx, |wb, _| {
            assert!(
                wb.has_pending_close(),
                "dirty close must prompt confirmation"
            );
            assert_eq!(wb.open_tab_count(), 3, "dirty tab must remain open");
        });

        // Cancel pending close keeps tab open, then re-trigger and confirm "Save and Close"
        VisualTestContext::update(vcx, |_window, cx| {
            workbench.update(cx, |wb, cx| wb.cancel_pending_close(cx));
        });
        vcx.run_until_parked();
        workbench.read_with(vcx, |wb, _| {
            assert!(!wb.has_pending_close());
            assert_eq!(wb.open_tab_count(), 3);
        });

        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.request_close_tab(app_tab_id, window, cx);
                wb.confirm_save_and_close_pending(window, cx);
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.open_tab_count() == 2)
        });
        assert!(!workbench.read_with(vcx, |wb, _| wb.has_pending_close()));
        let app_h_on_disk = std::fs::read_to_string(&app_h).unwrap();
        assert!(app_h_on_disk.contains("#define UART_BAUD 115200\n"));

        // 8. Switching to a second workspace directory updates root cleanly
        let root2 = unique_test_dir("second-ws");
        std::fs::write(root2.join("hello.c"), b"int hello(void){return 0;}\n").unwrap();
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.open_folder(root2.clone(), window, cx);
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.workspace_tree().is_some_and(|ws| {
                    ws.root_path != norm_root
                        && matches!(ws.root.load_state, DirectoryLoadState::Loaded { .. })
                })
            })
        });
        workbench.read_with(vcx, |wb, _| {
            let ws = wb.workspace_tree().unwrap();
            assert_eq!(ws.root.children.len(), 1);
            assert_eq!(ws.root.children[0].name, "hello.c");
        });

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&root2);
    }

    #[gpui_kit::test]
    fn workbench_runs_and_cancels_process_without_blocking_ui(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_shortcuts(cx);
        });

        let dir = unique_test_dir("process-state");
        let runtime = EngineRuntime::new().expect("engine runtime");
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                None,
                None,
                test_config(&dir),
                window,
                cx,
            )
        });

        // 1. Run a real quick Windows command collecting stdout & stderr
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                let req = ProcessRequest::new(TaskId(101), "cmd.exe", cwd)
                    .args(["/C", "echo ui-stdout-ok && echo ui-stderr-ok 1>&2"]);
                wb.start_process_request("stdout/stderr 测试".to_string(), req, window, cx);
            });
        });

        pump_until(vcx, 500, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.process_summary().is_some())
        });

        workbench.read_with(vcx, |wb, _| {
            let log = wb.output_log_joined();
            assert!(
                log.contains("ui-stdout-ok"),
                "missing stdout in UI log: {log}"
            );
            assert!(
                log.contains("ui-stderr-ok"),
                "missing stderr in UI log: {log}"
            );
            let summary = wb.process_summary().unwrap();
            assert!(
                summary.contains("退出码 0") || summary.contains("Exit code 0"),
                "unexpected process summary: {summary}"
            );
        });

        // 2. Start a long-running process and cancel it from the UI
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.on_run_cancellable_demo(&RunCancellableDemo, window, cx);
            });
        });
        vcx.run_until_parked();
        workbench.read_with(vcx, |wb, _| assert!(wb.has_running_process()));

        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.on_cancel_task(&CancelRunningTask, window, cx);
            });
        });

        pump_until(vcx, 500, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.process_summary().is_some())
        });

        workbench.read_with(vcx, |wb, _| {
            assert!(!wb.has_running_process());
            let summary = wb.process_summary().unwrap();
            assert!(
                summary.contains("已取消") || summary.contains("Cancelled"),
                "unexpected process summary: {summary}"
            );
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui_kit::test]
    fn e03_encoding_gbk_lossless_save_as_mixed_eol_and_conflict_recovery(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_shortcuts(cx);
        });

        let root = unique_test_dir("e03-encoding-save-as");
        let gbk_file = root.join("legacy_gbk.c");
        let other_file = root.join("other.h");
        let mixed_file = root.join("mixed_eol.c");

        let gbk_source = "/* STM32 旧工程 GBK 中文注释 */\r\nint motor_run(void) { return 0; }\r\n";
        let gbk_bytes =
            pinara_core::encode_document_bytes(gbk_source, TextEncoding::Gbk, LineEnding::CrLf)
                .expect("seed GBK bytes");
        std::fs::write(&gbk_file, &gbk_bytes).unwrap();
        std::fs::write(&other_file, b"#pragma once\nint other_fn(void);\n").unwrap();
        std::fs::write(&mixed_file, b"int a = 1;\r\nint b = 2;\nint c = 3;\r\n").unwrap();

        let runtime = EngineRuntime::new().expect("engine runtime");
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                Some(root.clone()),
                None,
                test_config(&root),
                window,
                cx,
            )
        });

        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.workspace_tree().is_some_and(|ws| {
                    matches!(ws.root.load_state, DirectoryLoadState::Loaded { .. })
                })
            })
        });
        dismiss_initial_trust_prompt(&workbench, vcx);

        // 1. Opening GBK without explicit encoding must NOT guess; shows DecodePrompt banner
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.open_path(gbk_file.clone(), window, cx);
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                matches!(
                    wb.document_banner(),
                    Some(DocumentBanner::DecodeFailed { .. })
                )
            })
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.draw(cx).clear(cx);
        });
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.open_tab_count(), 0);
        });

        // 2. Explicitly open with GBK -> lossless decode + non-UTF8 LSP note
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.open_path_with_encoding(gbk_file.clone(), Some(TextEncoding::Gbk), window, cx);
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.open_tab_count() == 1)
        });
        let original_doc_id = workbench.read_with(vcx, |wb, cx| {
            let meta = wb.document_meta().expect("GBK tab loaded");
            assert_eq!(meta.encoding, TextEncoding::Gbk);
            assert_eq!(meta.line_ending, LineEnding::CrLf);
            assert!(!meta.lsp_binding.utf8_compatible);
            assert!(wb.document_banner().is_none());
            assert!(
                wb.editor_adapter()
                    .snapshot_text(cx)
                    .contains("STM32 旧工程 GBK 中文注释")
            );
            meta.id
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.draw(cx).clear(cx);
        });

        // 3. Insert an emoji unmappable in GBK -> saving blocks with LossyEncodingPrompt,
        //    leaving the original GBK file on disk byte-for-byte untouched
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let editor = wb.editor_adapter().entity().clone();
                editor.update(cx, |state, cx| {
                    state.focus(window, cx);
                    let end = state.text().len();
                    state.set_selected_range(end..end, cx);
                    state.replace_text_in_range(None, "// 火箭 🚀\n", window, cx);
                });
            });
        });
        vcx.run_until_parked();

        // Trying to reopen dirty tab with another encoding must ask confirmation first
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.reopen_tab_with_encoding(
                    original_doc_id,
                    TextEncoding::Utf8 { bom: false },
                    false,
                    window,
                    cx,
                );
            });
        });
        vcx.run_until_parked();
        workbench.read_with(vcx, |wb, _| {
            assert!(matches!(
                wb.document_banner(),
                Some(DocumentBanner::DirtyReopenEncoding { .. })
            ));
        });

        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.save_current(window, cx));
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                matches!(
                    wb.document_banner(),
                    Some(DocumentBanner::LossyEncoding {
                        offending_char: '🚀',
                        ..
                    })
                )
            })
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.draw(cx).clear(cx);
        });
        assert_eq!(
            std::fs::read(&gbk_file).unwrap(),
            gbk_bytes,
            "original GBK file must stay completely untouched after lossy save failure"
        );

        // 4. Open second file and verify Save As refuses colliding with another open tab
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.open_path(other_file.clone(), window, cx));
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.open_tab_count() == 2)
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.activate_tab(original_doc_id, window, cx);
                wb.save_document_as(
                    original_doc_id,
                    SaveAsOptions {
                        target_path: other_file.clone(),
                        encoding: Some(TextEncoding::Utf8 { bom: false }),
                        line_ending: Some(LineEnding::Lf),
                        close_after_save: false,
                    },
                    window,
                    cx,
                );
            });
        });
        vcx.run_until_parked();
        workbench.read_with(vcx, |wb, _| {
            let meta = wb.tab_meta(original_doc_id).unwrap();
            assert_eq!(
                meta.encoding,
                TextEncoding::Gbk,
                "collision must not mutate tab"
            );
        });

        // 5. Save As UTF-8 + LF to a new .cpp file -> stable DocumentId, C++ highlight,
        //    Undo preserved, and original GBK file untouched
        let new_cpp_file = root.join("migrated_motor.cpp");
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.save_document_as(
                    original_doc_id,
                    SaveAsOptions {
                        target_path: new_cpp_file.clone(),
                        encoding: Some(TextEncoding::Utf8 { bom: false }),
                        line_ending: Some(LineEnding::Lf),
                        close_after_save: false,
                    },
                    window,
                    cx,
                );
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.tab_meta(original_doc_id).is_some_and(|m| {
                    !m.is_dirty() && m.encoding == TextEncoding::Utf8 { bom: false }
                })
            })
        });
        workbench.read_with(vcx, |wb, cx| {
            let meta = wb.tab_meta(original_doc_id).unwrap();
            assert_eq!(
                meta.id, original_doc_id,
                "DocumentId must remain stable across Save As"
            );
            assert_eq!(meta.line_ending, LineEnding::Lf);
            assert!(meta.lsp_binding.utf8_compatible);
            assert_eq!(wb.editor_adapter().language_display(), "C++");
            assert!(wb.editor_adapter().snapshot_text(cx).contains("火箭 🚀"));
        });
        assert_eq!(std::fs::read(&gbk_file).unwrap(), gbk_bytes);
        let cpp_raw = std::fs::read_to_string(&new_cpp_file).unwrap();
        assert!(cpp_raw.contains("// 火箭 🚀\n"));
        assert!(!cpp_raw.contains("\r\n"), "saved file must be pure LF");

        // Verify Undo stack survived Save As
        VisualTestContext::update(vcx, |window, cx| {
            window.dispatch_action(Box::new(Undo), cx);
        });
        vcx.run_until_parked();
        workbench.read_with(vcx, |wb, cx| {
            assert!(!wb.editor_adapter().snapshot_text(cx).contains("火箭 🚀"));
        });

        // 6. Mixed line endings: save blocks with MixedLineEndingPrompt, then explicit CRLF succeeds
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.open_path(mixed_file.clone(), window, cx));
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.open_tab_count() == 3)
        });
        let mixed_doc_id = workbench.read_with(vcx, |wb, _| {
            let meta = wb.document_meta().unwrap();
            assert_eq!(meta.line_ending, LineEnding::Mixed);
            meta.id
        });
        let raced = mixed_file.with_file_name("raced.c");
        for seed in [None, Some("first")] {
            if let Some(text) = seed {
                std::fs::write(&raced, text).unwrap();
            }
            VisualTestContext::update(vcx, |window, cx| {
                workbench.update(cx, |wb, cx| {
                    wb.save_document_as(
                        mixed_doc_id,
                        SaveAsOptions {
                            target_path: raced.clone(),
                            encoding: None,
                            line_ending: None,
                            close_after_save: false,
                        },
                        window,
                        cx,
                    );
                });
            });
            pump_until(vcx, 200, |cx| {
                workbench.read_with(cx, |wb, _| {
                    matches!(
                        wb.document_banner(),
                        Some(DocumentBanner::MixedLineEnding {
                            target_path: Some(_),
                            ..
                        })
                    )
                })
            });
            std::fs::write(&raced, "external").unwrap();
            VisualTestContext::update(vcx, |window, cx| {
                window.draw(cx).clear(cx);
                window.click("mixed-lf-save", cx);
            });
            pump_until(vcx, 200, |cx| {
                workbench.read_with(cx, |wb, _| {
                    !wb.tabs[&mixed_doc_id].is_saving && wb.document_banner().is_none()
                })
            });
            assert_eq!(std::fs::read(&raced).unwrap(), b"external");
            workbench.read_with(vcx, |wb, _| {
                let meta = &wb.tabs[&mixed_doc_id].meta;
                assert_eq!(meta.path_key, FilePathKey::from_path(&mixed_file));
                assert!(!meta.external_change_detected);
            });
        }

        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.save_document(mixed_doc_id, false, window, cx)
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                matches!(
                    wb.document_banner(),
                    Some(DocumentBanner::MixedLineEnding { .. })
                )
            })
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.draw(cx).clear(cx);
        });
        // Disk still has original mixed bytes
        assert_eq!(
            std::fs::read(&mixed_file).unwrap(),
            b"int a = 1;\r\nint b = 2;\nint c = 3;\r\n"
        );
        // Normalize explicitly to CRLF and save
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.set_tab_line_ending(mixed_doc_id, LineEnding::CrLf, cx);
                wb.save_document(mixed_doc_id, false, window, cx);
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.tab_meta(mixed_doc_id)
                    .is_some_and(|m| !m.is_dirty() && m.line_ending == LineEnding::CrLf)
            })
        });
        assert_eq!(
            std::fs::read(&mixed_file).unwrap(),
            b"int a = 1;\r\nint b = 2;\r\nint c = 3;\r\n"
        );

        // 7. External modification conflict -> blocks overwrite with ExternalConflictPrompt,
        //    then explicit force overwrite succeeds
        std::fs::write(&mixed_file, b"int external = 999;\r\n").unwrap();
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let editor = wb.editor_adapter().entity().clone();
                editor.update(cx, |state, cx| {
                    let end = state.text().len();
                    state.set_selected_range(end..end, cx);
                    state.replace_text_in_range(None, "int mine = 7;\n", window, cx);
                });
                wb.save_document(mixed_doc_id, false, window, cx);
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                matches!(
                    wb.document_banner(),
                    Some(DocumentBanner::ExternalConflict { .. })
                )
            })
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.draw(cx).clear(cx);
        });
        assert_eq!(
            std::fs::read(&mixed_file).unwrap(),
            b"int external = 999;\r\n",
            "conflict must preserve external disk content"
        );
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.save_document_force_overwrite(mixed_doc_id, false, window, cx);
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.tab_meta(mixed_doc_id).is_some_and(|m| !m.is_dirty())
            })
        });
        assert!(
            std::fs::read_to_string(&mixed_file)
                .unwrap()
                .contains("int mine = 7;\r\n")
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[gpui_kit::test]
    fn e04_live_watch_suppresses_self_save_handles_external_modify_delete_and_diff(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_shortcuts(cx);
        });

        let root = unique_test_dir("e04-watch-work");
        let main_c = root.join("main.c");
        std::fs::write(&main_c, b"int tick = 1;\r\nint led = 0;\r\n").unwrap();

        let runtime = EngineRuntime::new().expect("engine runtime");
        let cfg = WorkbenchConfig {
            watch_config: pinara_engine::watcher::WatchConfig {
                debounce: Duration::from_millis(50),
                cubemx_debounce: Duration::from_millis(140),
                self_write_ttl: Duration::from_millis(800),
                event_channel_capacity: 64,
                max_affected_dirs_per_batch: 16,
            },
            auto_probe_tools_on_startup: false,
            ..WorkbenchConfig::default()
        };
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                Some(root.clone()),
                Some(main_c.clone()),
                cfg,
                window,
                cx,
            )
        });

        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.open_tab_count() == 1
                    && wb.workspace_tree().is_some_and(|ws| {
                        matches!(ws.root.load_state, DirectoryLoadState::Loaded { .. })
                    })
            })
        });
        // Let OS file watch settle
        std::thread::sleep(Duration::from_millis(100));

        let doc_id = workbench.read_with(vcx, |wb, _| wb.active_tab_id().unwrap());

        // 1. In-app edit + atomic save MUST NOT trigger a watch-driven reload loop
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                // Queue the disk read, then edit before GPUI can deliver its completion.
                wb.open_or_reload_path_inner(main_c.clone(), Some(doc_id), None, false, window, cx);
                let editor = wb.editor_adapter().entity().clone();
                editor.update(cx, |state, cx| {
                    state.focus(window, cx);
                    let end = state.text().len();
                    state.set_selected_range(end..end, cx);
                    state.replace_text_in_range(None, "// 自身保存\n", window, cx);
                });
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.tabs[&doc_id].pending_reload.is_none())
        });
        workbench.read_with(vcx, |wb, cx| {
            assert!(wb.tabs[&doc_id].meta.is_dirty());
            assert!(
                wb.editor_adapter()
                    .snapshot_text(cx)
                    .contains("// 自身保存")
            );
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.save_current(window, cx);
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.tab_meta(doc_id).is_some_and(|m| !m.is_dirty())
            })
        });
        // Pump for 350ms to prove zero spurious external reload / conflict events arrive
        for _ in 0..35 {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(
                wb.external_reload_count(),
                0,
                "own atomic save must NEVER trigger external reload loop"
            );
            assert!(wb.document_banner().is_none());
            let meta = wb.tab_meta(doc_id).unwrap();
            assert!(!meta.external_change_detected);
        });

        // 2. External modification on CLEAN document reloads safely once while keeping DocumentId
        std::fs::write(&main_c, b"int tick = 100;\r\nint led = 1;\r\n").unwrap();
        pump_until(vcx, 300, |vcx| {
            workbench.read_with(vcx, |wb, cx| {
                wb.external_reload_count() == 1
                    && wb
                        .editor_adapter()
                        .snapshot_text(cx)
                        .contains("int tick = 100;")
            })
        });
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.active_tab_id(), Some(doc_id));
            let meta = wb.tab_meta(doc_id).unwrap();
            assert!(!meta.is_dirty());
            assert!(wb.document_banner().is_none());
        });

        // 3. External modification on DIRTY document preserves local edits + shows banner + diff
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let editor = wb.editor_adapter().entity().clone();
                editor.update(cx, |state, cx| {
                    let end = state.text().len();
                    state.set_selected_range(end..end, cx);
                    state.replace_text_in_range(None, "// local unsaved edit\n", window, cx);
                });
            });
        });
        vcx.run_until_parked();

        std::fs::write(&main_c, b"int tick = 999;\r\nint led = 2;\r\n").unwrap();
        pump_until(vcx, 300, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                matches!(
                    wb.document_banner(),
                    Some(DocumentBanner::ExternalModified {
                        doc_id: id,
                        diff_headline: Some(_),
                        ..
                    }) if *id == doc_id
                )
            })
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.draw(cx).clear(cx);
        });
        workbench.read_with(vcx, |wb, cx| {
            assert!(
                wb.editor_adapter()
                    .snapshot_text(cx)
                    .contains("local unsaved edit"),
                "dirty buffer must never be overwritten by external changes"
            );
            assert_eq!(
                wb.tab_meta(doc_id).unwrap().external_change_kind,
                ExternalChangeKind::Modified
            );
        });

        // Explicit diff comparison prints bounded diff lines into output panel
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.compare_tab_with_disk(doc_id, window, cx);
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.output_log_joined().contains(pinara_core::tr!(
                    "workbench.interaction.diff_label_buffer_vs_disk"
                ))
            })
        });

        workbench.read_with(vcx, |wb, cx| {
            let tab = wb.tabs.get(&doc_id).unwrap();
            let disk = tab.disk_snapshot.as_ref().expect("disk side of comparison");
            assert_eq!(
                disk.snapshot_text(cx),
                std::fs::read_to_string(&main_c)
                    .unwrap()
                    .replace("\r\n", "\n")
            );
            assert_ne!(disk.snapshot_text(cx), tab.editor.snapshot_text(cx));
        });
        VisualTestContext::update(vcx, |window, cx| window.draw(cx).clear(cx));

        // 4. External deletion preserves editor buffer, shows ExternalDeleted banner,
        //    and explicit re-save recreates the file cleanly
        std::fs::remove_file(&main_c).unwrap();
        pump_until(vcx, 300, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                matches!(
                    wb.document_banner(),
                    Some(DocumentBanner::ExternalDeleted { doc_id: id, .. }) if *id == doc_id
                )
            })
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.draw(cx).clear(cx);
        });
        workbench.read_with(vcx, |wb, cx| {
            assert!(
                wb.editor_adapter()
                    .snapshot_text(cx)
                    .contains("local unsaved edit")
            );
            assert_eq!(
                wb.tab_meta(doc_id).unwrap().external_change_kind,
                ExternalChangeKind::DeletedOrRenamed
            );
        });

        VisualTestContext::update(vcx, |window, cx| window.click("ext-del-close", cx));
        assert!(workbench.read_with(vcx, |wb, _| wb.has_pending_close()));
        VisualTestContext::update(vcx, |window, cx| {
            window.draw(cx).clear(cx);
            window.click("confirm-cancel-close", cx);
        });
        workbench.read_with(vcx, |wb, cx| {
            assert!(!wb.has_pending_close());
            assert!(wb.tabs[&doc_id].meta.is_dirty());
            assert!(
                wb.tabs[&doc_id]
                    .editor
                    .snapshot_text(cx)
                    .contains("local unsaved edit")
            );
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.save_document_force_overwrite(doc_id, false, window, cx);
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.tab_meta(doc_id)
                    .is_some_and(|m| !m.is_dirty() && !m.external_change_detected)
            })
        });
        let recreated = std::fs::read_to_string(&main_c).expect("re-saved file exists on disk");
        assert!(recreated.contains("local unsaved edit\r\n"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[gpui_kit::test]
    fn save_as_refuses_open_alias_and_pending_open_then_allows_retry(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        let (dir, path) = unique_test_c_file("save-as-conflict");
        let original = std::fs::read(&path).unwrap();
        let pending = dir.join("pending.c");
        std::fs::write(&pending, "pending").unwrap();
        let alias = dir.join("sub");
        std::fs::create_dir(&alias).unwrap();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            PinaraWorkbench::new_with_config(
                EngineRuntime::new().unwrap(),
                Some(dir.clone()),
                Some(path.clone()),
                WorkbenchConfig {
                    auto_probe_tools_on_startup: false,
                    ..test_config(&dir)
                },
                window,
                cx,
            )
        });
        pump_until(vcx, 200, |cx| {
            wb.read_with(cx, |wb, _| wb.open_tab_count() == 1)
        });
        let id = VisualTestContext::update(vcx, |window, cx| {
            wb.update(cx, |wb, cx| {
                let id = wb.new_untitled_tab(window, cx);
                wb.tabs[&id].editor.entity().update(cx, |state, cx| {
                    state.replace_text_in_range(None, "unsaved", window, cx);
                });
                id
            })
        });
        let options = |target_path, close_after_save| SaveAsOptions {
            target_path,
            encoding: None,
            line_ending: None,
            close_after_save,
        };
        let saved = dir.join("saved.c");
        for target in [
            path.clone(),
            alias.join("..").join(path.file_name().unwrap()),
            pending.clone(),
        ] {
            VisualTestContext::update(vcx, |window, cx| {
                wb.update(cx, |wb, cx| {
                    let pending_alias = alias.join("../pending.c");
                    wb.pending_opens
                        .insert(FilePathKey::from_path(&pending_alias), pending_alias);
                    wb.pending_window_close_after_saves = true;
                    let result = wb.save_document_as(id, options(target.clone(), true), window, cx);
                    if target == path {
                        assert!(matches!(result, SaveStart::Blocked));
                    }
                });
            });
            pump_until(vcx, 200, |cx| {
                wb.read_with(cx, |wb, _| !wb.tabs[&id].is_saving)
            });
            wb.read_with(vcx, |wb, cx| {
                assert!(wb.tabs[&id].meta.is_untitled && wb.tabs[&id].meta.is_dirty());
                assert_eq!(wb.tabs[&id].editor.snapshot_text(cx), "unsaved");
                assert!(!wb.pending_window_close_after_saves);
                assert!(wb.save_as_targets.is_empty());
            });
            assert_eq!(std::fs::read(&path).unwrap(), original);
            assert_eq!(std::fs::read(&pending).unwrap(), b"pending");
        }
        VisualTestContext::update(vcx, |window, cx| {
            wb.update(cx, |wb, cx| {
                wb.pending_opens.clear();
                let before = (wb.tabs[&id].meta.encoding, wb.tabs[&id].meta.line_ending);
                wb.save_document_as(id, options(saved.clone(), false), window, cx);
                wb.set_tab_line_ending(
                    id,
                    if before.1 == LineEnding::Lf {
                        LineEnding::CrLf
                    } else {
                        LineEnding::Lf
                    },
                    cx,
                );
                wb.convert_tab_encoding(id, TextEncoding::Gbk, cx);
                assert_eq!(
                    (wb.tabs[&id].meta.encoding, wb.tabs[&id].meta.line_ending),
                    before
                );
            });
        });
        pump_until(vcx, 200, |cx| {
            wb.read_with(cx, |wb, _| !wb.tabs[&id].is_saving)
        });
        wb.read_with(vcx, |wb, _| {
            assert_eq!(wb.open_tab_count(), 2);
            assert_eq!(wb.tab_strip.find_by_path(&wb.tabs[&id].meta.path), Some(id));
            assert!(!wb.tabs[&id].meta.is_untitled);
            assert!(wb.save_as_targets.is_empty());
        });
        assert_eq!(
            std::fs::read_to_string(saved).unwrap().trim_end(),
            "unsaved"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui_kit::test]
    fn audit_save_resuming_edits_cancels_exit_and_preserves_other_warnings(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        let (dir, path) = unique_test_c_file("resume-exit");
        let mixed = dir.join("mixed.c");
        std::fs::write(&mixed, "a\r\nb\n").unwrap();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            PinaraWorkbench::new_with_config(
                EngineRuntime::new().unwrap(),
                Some(dir.clone()),
                Some(path.clone()),
                WorkbenchConfig {
                    auto_probe_tools_on_startup: false,
                    ..test_config(&dir)
                },
                window,
                cx,
            )
        });
        pump_until(vcx, 200, |cx| {
            wb.read_with(cx, |wb, _| wb.open_tab_count() == 1)
        });
        let id = wb.read_with(vcx, |wb, _| wb.document_meta().unwrap().id);
        for mode in [AutoSaveMode::Off, AutoSaveMode::AfterDelay] {
            VisualTestContext::update(vcx, |window, cx| {
                wb.update(cx, |wb, cx| {
                    wb.settings_ui.config.auto_save = mode;
                    wb.tabs[&id].editor.entity().update(cx, |state, cx| {
                        state.replace_text_in_range(None, "before", window, cx)
                    });
                })
            });
            assert!(!vcx.simulate_close());
            VisualTestContext::update(vcx, |window, cx| {
                wb.update(cx, |wb, cx| {
                    wb.confirm_save_and_close_pending(window, cx);
                    assert!(wb.pending_window_close_after_saves);
                    wb.tabs[&id].editor.entity().update(cx, |state, cx| {
                        state.replace_text_in_range(None, "resumed", window, cx)
                    });
                })
            });
            pump_until(vcx, 200, |cx| {
                wb.read_with(cx, |wb, _| !wb.tabs[&id].is_saving)
            });
            wb.read_with(vcx, |wb, _| {
                assert!(!wb.pending_window_close_after_saves);
                assert!(wb.tabs[&id].meta.is_dirty());
            });
            if mode == AutoSaveMode::Off {
                VisualTestContext::update(vcx, |window, cx| {
                    wb.update(cx, |wb, cx| wb.save_current(window, cx))
                });
            } else {
                vcx.executor().advance_clock(Duration::from_secs(2));
            }
            pump_until(vcx, 200, |cx| {
                wb.read_with(cx, |wb, _| !wb.tabs[&id].meta.is_dirty())
            });
            assert!(std::fs::read_to_string(&path).unwrap().contains("resumed"));
        }
        VisualTestContext::update(vcx, |window, cx| {
            wb.update(cx, |wb, cx| {
                wb.settings_ui.config.auto_save = AutoSaveMode::Off;
                wb.open_path(mixed.clone(), window, cx);
            })
        });
        pump_until(vcx, 200, |cx| {
            wb.read_with(cx, |wb, _| wb.open_tab_count() == 2)
        });
        let other = wb.read_with(vcx, |wb, _| wb.document_meta().unwrap().id);
        for order in [[other, id], [id, other]] {
            for doc in order {
                VisualTestContext::update(vcx, |window, cx| {
                    wb.update(cx, |wb, cx| {
                        wb.save_document(doc, false, window, cx);
                    })
                });
                pump_until(vcx, 200, |cx| {
                    wb.read_with(cx, |wb, _| !wb.tabs[&doc].is_saving)
                });
            }
            assert!(wb.read_with(vcx, |wb,_| matches!(wb.document_banner(),Some(DocumentBanner::MixedLineEnding{doc_id,..}) if *doc_id == other)));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui_kit::test]
    fn tab_switch_autosave_and_dirty_window_close(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        let (dir, path) = unique_test_c_file("autosave-close");
        let other = dir.join("other.c");
        std::fs::write(&other, "").unwrap();
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            PinaraWorkbench::new_with_config(
                EngineRuntime::new().unwrap(),
                Some(dir.clone()),
                Some(path.clone()),
                WorkbenchConfig {
                    auto_probe_tools_on_startup: false,
                    ..test_config(&dir)
                },
                window,
                cx,
            )
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.open_tab_count() == 1)
        });
        let original = std::fs::read(&path).unwrap();
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.editor_adapter().entity().update(cx, |state, cx| {
                    state.replace_text_in_range(None, "// autosaved\n", window, cx);
                });
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.tab_strip.has_dirty_tabs())
        });
        assert!(!vcx.simulate_close());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                assert!(wb.pending_close_is_window_close());
                wb.cancel_pending_close(cx);
                wb.settings_ui.config.auto_save = AutoSaveMode::OnTabSwitch;
                wb.open_path(other.clone(), window, cx);
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.open_tab_count() == 2 && !wb.tab_strip.has_dirty_tabs()
            })
        });
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("// autosaved\r\n")
        );
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.editor_adapter().entity().update(cx, |state, cx| {
                    state.replace_text_in_range(None, "int saved;", window, cx);
                });
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.tab_strip.has_dirty_tabs())
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.new_untitled_tab(window, cx));
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| !wb.tab_strip.has_dirty_tabs())
        });
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "int saved;");
        assert!(vcx.simulate_close());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn write_test_cmd_shim(dir: &Path, name: &str, body: &str) -> PathBuf {
        std::fs::create_dir_all(dir).expect("create test shim dir");
        let path = dir.join(name);
        std::fs::write(&path, body).expect("write test cmd shim");
        path
    }

    #[gpui_kit::test]
    fn r02_tool_settings_multi_version_switch_error_paths_persist_and_reload(
        cx: &mut TestAppContext,
    ) {
        use pinara_core::ToolProbeStatus;
        use pinara_engine::tools::ToolDiscoveryOptions;

        cx.background_executor.allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_shortcuts(cx);
        });

        let tools_root = unique_test_dir("r02-tools");
        let config_dir = unique_test_dir("r02-cfg");

        let cmake_v1_dir = tools_root.join("cmake_3_31");
        let cmake_v2_dir = tools_root.join("cmake_4_4");
        let ninja_dir = tools_root.join("ninja_bin");
        let gcc_dir = tools_root.join("arm_gcc");
        let extra_openocd_root = tools_root.join("extra_openocd");
        let extra_openocd_bin = extra_openocd_root.join("bin");
        let extra_openocd_scripts = extra_openocd_root.join("openocd").join("scripts");
        std::fs::create_dir_all(extra_openocd_scripts.join("target")).unwrap();

        let cmake_v1 = write_test_cmd_shim(
            &cmake_v1_dir,
            "cmake.cmd",
            "@echo off\r\necho cmake version 3.31.4\r\n",
        );
        let cmake_v2 = write_test_cmd_shim(
            &cmake_v2_dir,
            "cmake.cmd",
            "@echo off\r\necho cmake version 4.4.2\r\n",
        );
        let _ninja = write_test_cmd_shim(&ninja_dir, "ninja.cmd", "@echo off\r\necho 1.13.2\r\n");
        let _gcc = write_test_cmd_shim(
            &gcc_dir,
            "arm-none-eabi-gcc.cmd",
            "@echo off\r\necho arm-none-eabi-gcc.exe (Arm GNU Toolchain 15.3.Rel1) 15.3.1 20260627\r\n",
        );
        let _openocd = write_test_cmd_shim(
            &extra_openocd_bin,
            "openocd.cmd",
            "@echo off\r\necho xPack Open On-Chip Debugger 0.12.0+dev-02228 (2025-10-04) 1>&2\r\n",
        );
        let wrong_tool = write_test_cmd_shim(
            &tools_root,
            "wrong_tool.cmd",
            "@echo off\r\necho 1.13.2\r\n",
        );

        let fake_path_env =
            std::env::join_paths([&cmake_v1_dir, &cmake_v2_dir, &ninja_dir, &gcc_dir]).unwrap();
        let discovery_opts = ToolDiscoveryOptions {
            working_dir: tools_root.clone(),
            search_path_env: Some(fake_path_env),
            extra_search_dirs: Vec::new(),
            include_system_common_dirs: false,
            include_cmd_shims: true,
            timeout: Duration::from_secs(5),
            probe_epoch: 0,
        };

        let wb_config = WorkbenchConfig {
            config_dir: Some(config_dir.clone()),
            tool_discovery_override: Some(discovery_opts.clone()),
            auto_probe_tools_on_startup: true,
            ..WorkbenchConfig::default()
        };

        let runtime = EngineRuntime::new().expect("engine runtime");
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                None,
                None,
                wb_config.clone(),
                window,
                cx,
            )
        });

        // Wait for startup load + background probe
        pump_until(vcx, 250, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.tools_config_loaded()
                    && !wb.is_tools_probing()
                    && wb.tools_probe_report().is_some()
            })
        });

        // Open settings UI and render full frame to guard against stack-frame or layout bugs
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.open_tool_settings(window, cx));
            window.refresh();
            let _ = window.draw(cx);
        });

        workbench.read_with(vcx, |wb, cx| {
            assert!(wb.is_tool_settings_open());
            assert!(wb.tools_config_load_error().is_none());
            assert!(!wb.tools_config_dirty());
            let report = wb.tools_probe_report().unwrap();
            let cmake = report.entry(ToolKind::Cmake).unwrap();
            assert_eq!(cmake.available_candidate_count(), 2);
            assert_eq!(
                cmake.active.as_ref().and_then(|c| c.version.as_deref()),
                Some("3.31.4")
            );
            assert_eq!(wb.ready_tool_path(ToolKind::Cmake), Some(cmake_v1.clone()));
            assert!(
                wb.tools_settings
                    .draft_config
                    .configured_path(ToolKind::Cmake)
                    .is_none()
            );
            assert_eq!(
                wb.tools_settings.path_inputs[&ToolKind::Cmake]
                    .read(cx)
                    .value()
                    .as_ref(),
                pinara_core::strip_windows_verbatim_prefix(&cmake_v1).to_string_lossy()
            );
            assert_eq!(
                wb.tools_settings.path_inputs[&ToolKind::Clangd]
                    .read(cx)
                    .value()
                    .as_ref(),
                ""
            );
            assert!(report.entry(ToolKind::Ninja).unwrap().is_ready());
            assert!(report.entry(ToolKind::ArmGcc).unwrap().is_ready());
            // Missing tools must never be faked
            assert!(
                report
                    .entry(ToolKind::Clangd)
                    .unwrap()
                    .effective_status()
                    .is_missing()
            );
            assert!(
                report
                    .entry(ToolKind::ArmGdb)
                    .unwrap()
                    .effective_status()
                    .is_missing()
            );
            assert!(
                report
                    .entry(ToolKind::OpenOcd)
                    .unwrap()
                    .effective_status()
                    .is_missing()
            );
        });

        // 1) Switch CMake to second discovered version (4.4.2)
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.select_tool_candidate(ToolKind::Cmake, cmake_v2.clone(), window, cx);
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.is_tools_probing()
                    && wb
                        .tools_probe_report()
                        .and_then(|r| r.entry(ToolKind::Cmake))
                        .and_then(|e| e.active.as_ref())
                        .and_then(|c| c.version.as_deref())
                        == Some("4.4.2")
            })
        });
        workbench.read_with(vcx, |wb, _| {
            assert!(wb.tools_config_dirty());
            assert_eq!(wb.ready_tool_path(ToolKind::Cmake), Some(cmake_v2.clone()));
        });

        // 2) Verify error path samples in UI: NotFound, NotAFile (directory), WrongTool
        let missing_exe = tools_root.join("nonexistent_gdb.exe");
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.set_tool_configured_path(
                    ToolKind::ArmGdb,
                    Some(missing_exe.clone()),
                    true,
                    window,
                    cx,
                );
                wb.set_tool_configured_path(
                    ToolKind::Clangd,
                    Some(wrong_tool.clone()),
                    true,
                    window,
                    cx,
                );
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.is_tools_probing()
                    && matches!(
                        wb.tools_probe_report()
                            .and_then(|r| r.entry(ToolKind::ArmGdb))
                            .map(|e| e.effective_status()),
                        Some(ToolProbeStatus::NotFound { .. })
                    )
                    && matches!(
                        wb.tools_probe_report()
                            .and_then(|r| r.entry(ToolKind::Clangd))
                            .map(|e| e.effective_status()),
                        Some(ToolProbeStatus::WrongTool { .. })
                    )
            })
        });

        // Point ArmGdb to a directory -> NotAFile
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.set_tool_configured_path(
                    ToolKind::ArmGdb,
                    Some(tools_root.clone()),
                    true,
                    window,
                    cx,
                );
            });
            window.refresh();
            let _ = window.draw(cx);
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.is_tools_probing()
                    && matches!(
                        wb.tools_probe_report()
                            .and_then(|r| r.entry(ToolKind::ArmGdb))
                            .map(|e| e.effective_status()),
                        Some(ToolProbeStatus::NotAFile { .. })
                    )
            })
        });

        // Reset ArmGdb and Clangd back to auto -> cleanly return to Missing
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.set_tool_configured_path(ToolKind::ArmGdb, None, false, window, cx);
                wb.set_tool_configured_path(ToolKind::Clangd, None, true, window, cx);
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.is_tools_probing()
                    && wb
                        .tools_probe_report()
                        .and_then(|r| r.entry(ToolKind::ArmGdb))
                        .is_some_and(|e| e.effective_status().is_missing())
                    && wb
                        .tools_probe_report()
                        .and_then(|r| r.entry(ToolKind::Clangd))
                        .is_some_and(|e| e.effective_status().is_missing())
            })
        });

        // 3) Add extra search dir -> discovers OpenOCD + built-in scripts directory
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.add_tool_search_dir(extra_openocd_root.clone(), window, cx);
            });
        });
        pump_until(vcx, 250, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.is_tools_probing()
                    && wb
                        .tools_probe_report()
                        .and_then(|r| r.entry(ToolKind::OpenOcd))
                        .is_some_and(|e| e.is_ready())
            })
        });
        workbench.read_with(vcx, |wb, cx| {
            let openocd = wb
                .tools_probe_report()
                .unwrap()
                .entry(ToolKind::OpenOcd)
                .unwrap();
            assert_eq!(
                wb.tools_settings.path_inputs[&ToolKind::OpenOcd]
                    .read(cx)
                    .value()
                    .as_ref(),
                pinara_core::strip_windows_verbatim_prefix(openocd.active_path().unwrap())
                    .to_string_lossy()
            );
            let note = openocd
                .active
                .as_ref()
                .and_then(|c| c.extra_note.as_deref())
                .unwrap_or("");
            assert!(
                note.starts_with(&pinara_core::tr!(
                    "engine.tools.openocd_scripts_dir",
                    path = ""
                )),
                "unexpected OpenOCD note: {note}"
            );
        });

        // 4) Persist user config atomically to isolated `config_dir/tools.toml`
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.save_tools_config(window, cx));
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| !wb.tools_saving() && !wb.tools_config_dirty())
        });
        assert!(config_dir.join("tools.toml").is_file());

        // 5) Simulate tool version upgrade before restart -> verify reload + version drift warning!
        write_test_cmd_shim(
            &cmake_v2_dir,
            "cmake.cmd",
            "@echo off\r\necho cmake version 4.5.0\r\n",
        );

        let (wb2, vcx2) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                None,
                None,
                wb_config.clone(),
                window,
                cx,
            )
        });
        pump_until(vcx2, 250, |vcx| {
            wb2.read_with(vcx, |wb, _| {
                wb.tools_config_loaded()
                    && !wb.is_tools_probing()
                    && wb.tools_probe_report().is_some()
            })
        });

        VisualTestContext::update(vcx2, |window, cx| {
            wb2.update(cx, |wb, cx| wb.open_tool_settings(window, cx));
            window.refresh();
            let _ = window.draw(cx);
        });

        wb2.read_with(vcx2, |wb, _| {
            let report = wb.tools_probe_report().unwrap();
            let cmake = report.entry(ToolKind::Cmake).unwrap();
            assert_eq!(wb.ready_tool_path(ToolKind::Cmake), Some(cmake_v2.clone()));
            assert_eq!(
                cmake.active.as_ref().and_then(|c| c.version.as_deref()),
                Some("4.5.0")
            );
            assert!(report.has_version_drift());
            let drift = cmake
                .version_drift
                .as_ref()
                .expect("expected version drift");
            assert_eq!(drift.previous_version, "4.4.2");
            assert_eq!(drift.current_version, "4.5.0");
            // Extra search dir persisted too -> OpenOCD stays ready
            assert!(report.entry(ToolKind::OpenOcd).unwrap().is_ready());
        });

        let _ = std::fs::remove_dir_all(&tools_root);
        let _ = std::fs::remove_dir_all(&config_dir);
    }

    #[gpui_kit::test]
    fn r02_corrupted_config_never_overwritten_and_hanging_probe_cancellable(
        cx: &mut TestAppContext,
    ) {
        use pinara_engine::tools::ToolDiscoveryOptions;

        cx.background_executor.allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_shortcuts(cx);
        });

        let tools_root = unique_test_dir("r02-cancel");
        let config_dir = unique_test_dir("r02-corrupt-cfg");

        let corrupt_toml = "schema_version = [corrupted user config\n";
        let cfg_file = config_dir.join("tools.toml");
        std::fs::write(&cfg_file, corrupt_toml).unwrap();

        let hanging_openocd = write_test_cmd_shim(
            &tools_root,
            "hang_openocd.cmd",
            "@echo off\r\npowershell.exe -NoProfile -Command \"Start-Sleep -Seconds 30\"\r\n",
        );

        let discovery_opts = ToolDiscoveryOptions {
            working_dir: tools_root.clone(),
            search_path_env: Some(std::ffi::OsString::new()),
            extra_search_dirs: Vec::new(),
            include_system_common_dirs: false,
            include_cmd_shims: false,
            timeout: Duration::from_secs(15),
            probe_epoch: 0,
        };

        let wb_config = WorkbenchConfig {
            config_dir: Some(config_dir.clone()),
            tool_discovery_override: Some(discovery_opts),
            auto_probe_tools_on_startup: true,
            ..WorkbenchConfig::default()
        };

        let runtime = EngineRuntime::new().expect("engine runtime");
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(runtime.clone(), None, None, wb_config, window, cx)
        });

        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.tools_config_loaded()
                    && !wb.is_tools_probing()
                    && wb.tools_probe_report().is_some()
            })
        });

        // Open settings UI and draw with corrupted-config alert banner visible
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.open_tool_settings(window, cx));
            window.refresh();
            let _ = window.draw(cx);
        });

        workbench.read_with(vcx, |wb, _| {
            assert!(
                wb.tools_config_load_error().is_some(),
                "corrupted tools.toml must surface load error"
            );
        });
        // Original corrupted user file MUST remain completely untouched
        assert_eq!(std::fs::read_to_string(&cfg_file).unwrap(), corrupt_toml);

        // Start a hanging single-tool probe and cancel it from the UI
        let cancel_started = std::time::Instant::now();
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.set_tool_configured_path(
                    ToolKind::OpenOcd,
                    Some(hanging_openocd.clone()),
                    true,
                    window,
                    cx,
                );
            });
        });
        vcx.run_until_parked();
        workbench.read_with(vcx, |wb, _| assert!(wb.is_tools_probing()));

        VisualTestContext::update(vcx, |_window, cx| {
            workbench.update(cx, |wb, cx| wb.cancel_toolchain_probe(cx));
        });
        vcx.run_until_parked();

        workbench.read_with(vcx, |wb, _| {
            assert!(!wb.is_tools_probing());
            assert!(wb.output_log_joined().contains(pinara_core::tr!(
                "workbench.interaction.log_toolchain_probe_cancelled"
            )));
        });
        assert!(
            cancel_started.elapsed() < Duration::from_secs(4),
            "cancelling hanging tool probe took too long"
        );

        let _ = std::fs::remove_dir_all(&tools_root);
        let _ = std::fs::remove_dir_all(&config_dir);
    }

    fn write_stm32_minimal_fixture(dest: &Path, include_presets: bool) {
        super::arm_build::write_cmake(dest, "pinara_minimal.elf", "cortex-m4", include_presets);
    }

    #[gpui_kit::test]
    fn sidebar_cmake_section_search_view_and_new_file_flow(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;

        cx.background_executor.allow_parking();
        let runtime = EngineRuntime::new().expect("engine runtime");
        let ws_dir = unique_test_dir("sidebar-ws");
        let config_dir = unique_test_dir("sidebar-cfg");
        write_stm32_minimal_fixture(&ws_dir, true);

        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            gpui_kit::base::set_reduce_motion_preference(
                gpui_kit::base::ReduceMotionPreference::Allow,
                cx,
            );
            PinaraWorkbench::new_with_config(
                runtime,
                Some(ws_dir.clone()),
                None,
                WorkbenchConfig {
                    config_dir: Some(config_dir.clone()),
                    ..WorkbenchConfig::default()
                },
                window,
                cx,
            )
        });
        pump_until(vcx, 1200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.cmake_preset_catalog().is_some()
                    && !wb.is_cmake_inspecting()
                    && wb.is_workspace_trust_modal_open()
            })
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
            window.click("workspace-trust-modal-restrict", cx);
        });
        vcx.run_until_parked();

        let (initial_toggle_bounds, open_new_tab_left) =
            VisualTestContext::update(vcx, |window, cx| {
                window.render_frame(cx);
                let toggle = window.find("btn-toggle-sidebar");
                assert!(toggle.visible());
                let new_tab_left = window.find("btn-new-tab").bounds().left();
                (toggle.bounds(), new_tab_left)
            });
        let closed_min_left = initial_toggle_bounds.right() + px(3.5);
        assert!(
            open_new_tab_left > closed_min_left + px(150.),
            "expected open titlebar controls to sit right of open sidebar: {open_new_tab_left:?}"
        );
        for visible in [false, true, false, true] {
            VisualTestContext::update(vcx, |window, cx| {
                window.click("btn-toggle-sidebar", cx);
            });
            let mut saw_intermediate_slide = false;
            // Advance frames so the sidebar collapse/expand spring finishes settling,
            // verifying on every frame that the toggle button stays pinned in place.
            for _ in 0..80 {
                vcx.executor().advance_clock(Duration::from_millis(16));
                VisualTestContext::update(vcx, |window, cx| {
                    window.render_frame(cx);
                    let toggle = window.find("btn-toggle-sidebar");
                    assert!(toggle.visible());
                    assert_eq!(
                        toggle.bounds(),
                        initial_toggle_bounds,
                        "sidebar toggle button must stay stationary on every transition frame"
                    );
                    let new_tab_bounds = window.find("btn-new-tab").bounds();
                    assert!(
                        new_tab_bounds.left() >= closed_min_left,
                        "titlebar controls must never overlap stationary toggle button: {new_tab_bounds:?} vs {initial_toggle_bounds:?}"
                    );
                    if new_tab_bounds.left() > closed_min_left + px(15.)
                        && new_tab_bounds.left() < open_new_tab_left - px(15.)
                    {
                        saw_intermediate_slide = true;
                    }
                });
            }
            assert!(
                saw_intermediate_slide,
                "sidebar transition should animate smoothly through intermediate positions"
            );
            VisualTestContext::update(vcx, |window, _cx| {
                assert_eq!(window.try_find("sidebar-project-title").is_some(), visible);
                let mut previous = initial_toggle_bounds;
                for id in [
                    "show-files",
                    "btn-sidebar-search",
                    "btn-sidebar-ssh",
                    "btn-sidebar-git",
                    "btn-sidebar-cmake",
                    "btn-status-settings",
                ] {
                    let button = window.find(id);
                    assert!(button.visible(), "{id}");
                    let bounds = button.bounds();
                    assert_eq!(bounds.center().x, initial_toggle_bounds.center().x, "{id}");
                    assert!(bounds.top() >= previous.bottom(), "{id}");
                    previous = bounds;
                }
                assert!(previous.bottom() >= window.viewport_size().height - px(10.));
                assert_eq!(
                    window.find("btn-toggle-sidebar").bounds(),
                    initial_toggle_bounds
                );
            });
        }

        // Mid-transition reversal: clicking the stationary toggle button while collapsing
        // must respond in place and reverse smoothly back to expanded without shifting bounds.
        VisualTestContext::update(vcx, |window, cx| {
            window.click("btn-toggle-sidebar", cx);
        });
        for _ in 0..3 {
            vcx.executor().advance_clock(Duration::from_millis(16));
            VisualTestContext::update(vcx, |window, cx| {
                window.render_frame(cx);
                assert_eq!(
                    window.find("btn-toggle-sidebar").bounds(),
                    initial_toggle_bounds
                );
            });
        }
        VisualTestContext::update(vcx, |window, cx| {
            let mid_left = window.find("btn-new-tab").bounds().left();
            assert!(
                mid_left > closed_min_left + px(15.) && mid_left < open_new_tab_left - px(15.),
                "expected mid-collapse position before reversal, got {mid_left:?}"
            );
            window.click("btn-toggle-sidebar", cx);
        });
        for _ in 0..80 {
            vcx.executor().advance_clock(Duration::from_millis(16));
            VisualTestContext::update(vcx, |window, cx| {
                window.render_frame(cx);
                assert_eq!(
                    window.find("btn-toggle-sidebar").bounds(),
                    initial_toggle_bounds
                );
            });
        }
        VisualTestContext::update(vcx, |window, _cx| {
            assert!(window.try_find("sidebar-project-title").is_some());
        });

        // CMake build is a dedicated sidebar view (alongside Files / Search / Git):
        // clicking btn-sidebar-cmake switches sidebar_view to Cmake and renders the standalone view.
        VisualTestContext::update(vcx, |window, cx| {
            assert!(window.try_find("btn-sidebar-cmake").is_some());
            assert!(window.try_find("sidebar-project-title").is_some());
            assert!(window.try_find("btn-cmake-build-now").is_none());
            window.click("btn-sidebar-cmake", cx);
        });
        vcx.run_until_parked();
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.sidebar_view_kind(), SidebarView::Cmake);
            assert!(wb.is_cmake_project_open());
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
        });
        VisualTestContext::update(vcx, |window, _cx| {
            assert!(window.try_find("btn-sidebar-cmake").is_some());
            assert!(window.try_find("btn-cmake-build-now").is_some());
            assert!(window.try_find("btn-cmake-preset-picker").is_some());
            assert!(window.try_find("btn-cmake-rebuild-now").is_some());
            assert!(window.try_find("sidebar-project-title").is_none());
        });
        VisualTestContext::update(vcx, |window, cx| window.draw(cx).clear(cx));

        // Toggling CMake again returns cleanly to the Files view, with no embedded CMake accordion inside Files.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.toggle_cmake_project_panel(window, cx));
        });
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.sidebar_view_kind(), SidebarView::Files);
            assert!(!wb.is_cmake_project_open());
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
        });
        VisualTestContext::update(vcx, |window, _cx| {
            assert!(window.try_find("btn-sidebar-cmake").is_some());
            assert!(window.try_find("btn-cmake-build-now").is_none());
            assert!(window.try_find("sidebar-project-title").is_some());
        });
        VisualTestContext::update(vcx, |window, cx| window.draw(cx).clear(cx));

        // Click a virtualized search result to open the matching file.
        VisualTestContext::update(vcx, |window, cx| {
            window.click("btn-sidebar-search", cx);
            workbench.update(cx, |wb, cx| {
                assert_eq!(wb.sidebar_view, SidebarView::Search);
                wb.start_workspace_search("G_LED_TICKS".into(), window, cx);
            });
        });
        pump_until(vcx, 1200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.workspace_search.running && wb.workspace_search.result.is_some()
            })
        });
        VisualTestContext::update(vcx, |window, cx| window.draw(cx).clear(cx));
        let hit = workbench.read_with(vcx, |wb, _| {
            let res = wb.workspace_search.result.as_ref().unwrap();
            assert!(res.matches.len() >= 2, "{:?}", res.matches);
            res.matches[0].clone()
        });
        assert!(hit.path.ends_with("main.c"));
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
        });
        let row = workbench.read_with(vcx, |wb, _| {
            wb.workspace_search
                .list
                .bounds_for_item(0)
                .expect("visible hit")
        });
        // The file header is above the first match in the same virtual row.
        let click = gpui_kit::point(row.center().x, row.bottom() - px(11.));
        vcx.simulate_click(click, gpui_kit::Modifiers::none());
        pump_until(vcx, 1200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.open_tab_count() == 1)
        });
        workbench.read_with(vcx, |wb, cx| {
            assert_eq!(wb.active_tab_path(), Some(hit.path.as_path()));
            assert_eq!(wb.editor_adapter().cursor_position(cx).line + 1, hit.line);
        });

        // New file in workspace root (nothing selected): created, opened, never overwriting.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.sidebar_view = SidebarView::Files;
                wb.settings_ui.config.show_outline = true;
                wb.toggle_outline_expanded(cx);
                assert!(
                    wb.outline_panel
                        .symbols()
                        .iter()
                        .any(|sym| sym.name == "main")
                );
                wb.tree_state
                    .update(cx, |s, cx| s.set_selected_index(None, cx));
                wb.begin_new_entry(false, window, cx);
                wb.new_entry_input
                    .update(cx, |i, cx| i.set_value("新建 文件.c", window, cx));
            });
        });
        VisualTestContext::update(vcx, |window, cx| window.draw(cx).clear(cx));
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.commit_new_entry(window, cx));
        });
        pump_until(vcx, 1200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.open_tab_count() == 2)
        });
        assert!(ws_dir.join("新建 文件.c").is_file());
        for visible in [false, true] {
            VisualTestContext::update(vcx, |window, cx| {
                window.render_frame(cx);
                window.click(
                    if visible {
                        "show-files"
                    } else {
                        "btn-toggle-sidebar"
                    },
                    cx,
                );
            });
            for _ in 0..80 {
                vcx.executor().advance_clock(Duration::from_millis(16));
                VisualTestContext::update(vcx, |window, cx| {
                    window.render_frame(cx);
                    assert_eq!(
                        window.find("btn-toggle-sidebar").bounds(),
                        initial_toggle_bounds
                    );
                    let tabs_bounds = window.find("editor-tabs").bounds();
                    assert!(
                        tabs_bounds.left() >= closed_min_left,
                        "open editor tabs must stay clear of stationary sidebar toggle on every frame: {tabs_bounds:?} vs {initial_toggle_bounds:?}"
                    );
                });
            }
            VisualTestContext::update(vcx, |window, _cx| {
                assert_eq!(window.try_find("sidebar-project-title").is_some(), visible);
            });
        }
        VisualTestContext::update(vcx, |window, cx| window.draw(cx).clear(cx));
        workbench.read_with(vcx, |wb, _| assert!(wb.outline_panel.symbols().is_empty()));
    }

    fn open_cmake_test_workspace<'a>(
        cx: &'a mut TestAppContext,
        runtime: EngineRuntime,
        ws_dir: &Path,
        config_dir: &Path,
    ) -> (Entity<PinaraWorkbench>, &'a mut VisualTestContext) {
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            PinaraWorkbench::new_with_config(
                runtime,
                Some(ws_dir.to_owned()),
                None,
                WorkbenchConfig {
                    config_dir: Some(config_dir.to_owned()),
                    auto_probe_tools_on_startup: true,
                    ..WorkbenchConfig::default()
                },
                window,
                cx,
            )
        });

        // Wait for read-only workspace + presets scan AND startup real toolchain probe
        pump_until(vcx, 1200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.cmake_preset_catalog().is_some()
                    && !wb.is_cmake_inspecting()
                    && wb.tools_probe_report().is_some()
                    && !wb.is_tools_probing()
            })
        });
        (workbench, vcx)
    }

    #[gpui_kit::test]
    fn b01_cmake_presets_trust_gate_real_file_api_and_project_config_persistence(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        let runtime = EngineRuntime::new().expect("engine runtime");
        let ws_dir = unique_test_dir("b01-real-ws");
        let config_dir = unique_test_dir("b01-cfg");
        write_stm32_minimal_fixture(&ws_dir, true);

        let (workbench, vcx) = open_cmake_test_workspace(cx, runtime, &ws_dir, &config_dir);

        // 1) Strictly read-only on untrusted open: presets detected, NO build/ or .pinara/ created
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.workspace_trust_state(), WorkspaceTrustState::Untrusted);
            assert_eq!(wb.selected_cmake_preset(), Some("Debug"));
            assert!(wb.cmake_file_api_snapshot().is_none());
            assert!(!ws_dir.join("build").exists());
            assert!(!ws_dir.join(".pinara").exists());
            assert!(wb.ready_tool_path(ToolKind::Cmake).is_some());
        });

        // 2) Open CMake Project panel and render a real GPUI frame
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.open_cmake_project_panel(window, cx));
        });
        vcx.run_until_parked();
        let _ = VisualTestContext::update(vcx, |window, cx| window.draw(cx));

        // 3) Explicitly trust and run real `cmake --preset Debug` + File API query
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.trust_and_configure_cmake(window, cx));
        });
        pump_until(vcx, 2000, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.is_cmake_configuring() && wb.cmake_file_api_snapshot().is_some()
            })
        });
        let _ = VisualTestContext::update(vcx, |window, cx| window.draw(cx));

        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.workspace_trust_state(), WorkspaceTrustState::Trusted);
            let snap = wb
                .cmake_file_api_snapshot()
                .expect("Debug File API snapshot");
            assert_eq!(snap.configure_preset.as_deref(), Some("Debug"));
            assert_eq!(snap.generator_name, "Ninja");
            assert!(snap.compile_commands.is_ready_for_clangd());

            let target = wb
                .selected_cmake_target()
                .expect("selected executable target");
            assert_eq!(target.name, "pinara_minimal.elf");
            assert!(
                target
                    .primary_artifact
                    .as_ref()
                    .is_some_and(|a| a.is_elf_candidate && a.relative_path == "pinara_minimal.elf")
            );
            assert!(matches!(
                snap.check_arm_gcc_consistency(wb.ready_tool_path(ToolKind::ArmGcc).as_deref()),
                ToolchainConsistencyStatus::Matched { .. }
            ));
        });

        // 4) Switch preset to Release -> stale Debug snapshot clears immediately
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.select_cmake_preset("Release".to_string(), window, cx);
            });
        });
        vcx.run_until_parked();
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.selected_cmake_preset(), Some("Release"));
            assert!(wb.cmake_file_api_snapshot().is_none());
        });

        // Configure Release and save `.pinara/project.toml`
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.trust_and_configure_cmake(window, cx));
        });
        pump_until(vcx, 2000, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.is_cmake_configuring() && wb.cmake_file_api_snapshot().is_some()
            })
        });

        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.save_project_config(window, cx));
        });
        pump_until(vcx, 400, |vcx| {
            workbench.read_with(vcx, |wb, _| !wb.is_saving_project_config())
        });

        let project_toml = std::fs::read_to_string(ws_dir.join(".pinara").join("project.toml"))
            .expect("project.toml must exist after explicit save");
        assert!(project_toml.contains("configure_preset = \"Release\""));
        assert!(project_toml.contains("target = \"pinara_minimal.elf\""));
        // Verify compile facts (macros/includes/sources) are NEVER copied into .pinara/project.toml
        assert!(!project_toml.contains("main.c"));
        assert!(!project_toml.contains("cortex-m4"));

        // 5) Re-open workspace: remembered Trusted state persists without re-prompting,
        // while saved preset + cached File API still load strictly read-only.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.open_folder(ws_dir.clone(), window, cx));
        });
        pump_until(vcx, 800, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.cmake_preset_catalog().is_some() && !wb.is_cmake_inspecting()
            })
        });
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.workspace_trust_state(), WorkspaceTrustState::Trusted);
            assert!(!wb.is_workspace_trust_modal_open());
            assert_eq!(wb.selected_cmake_preset(), Some("Release"));
            assert!(
                wb.cmake_file_api_snapshot()
                    .is_some_and(|s| s.configure_preset.as_deref() == Some("Release"))
            );
        });

        let _ = std::fs::remove_dir_all(&ws_dir);
        let _ = std::fs::remove_dir_all(&config_dir);
    }

    #[gpui_kit::test]
    fn b01_minimal_preset_preview_merge_and_corrupted_project_config_protection(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        let runtime = EngineRuntime::new().expect("engine runtime");
        let ws_dir = unique_test_dir("b01-nopreset");
        let config_dir = unique_test_dir("b01-nopreset-cfg");
        write_stm32_minimal_fixture(&ws_dir, false);

        // Pre-seed a corrupted `.pinara/project.toml` to verify zero silent overwrite
        std::fs::create_dir_all(ws_dir.join(".pinara")).unwrap();
        let bad_toml = "schema_version = 99\nname = \"corrupt\"\n[build]\nprovider = \"cmake\"\n";
        std::fs::write(ws_dir.join(".pinara").join("project.toml"), bad_toml).unwrap();

        let (workbench, vcx) = open_cmake_test_workspace(cx, runtime, &ws_dir, &config_dir);

        workbench.read_with(vcx, |wb, _| {
            assert!(wb.cmake_project_config_error().is_some());
            assert!(wb.selected_cmake_preset().is_none());
            assert!(!ws_dir.join("CMakePresets.json").exists());
        });
        // Corrupted project.toml bytes must remain untouched
        assert_eq!(
            std::fs::read_to_string(ws_dir.join(".pinara").join("project.toml")).unwrap(),
            bad_toml
        );

        // Open panel and preview minimal Debug preset (must NOT write to disk yet)
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.open_cmake_project_panel(window, cx);
                wb.preview_minimal_cmake_presets("Debug", "Debug", cx);
            });
        });
        vcx.run_until_parked();
        let _ = VisualTestContext::update(vcx, |window, cx| window.draw(cx));

        workbench.read_with(vcx, |wb, _| {
            let preview = wb
                .cmake_preset_draft_preview()
                .expect("minimal preset preview must be ready");
            assert!(!preview.will_merge_existing);
            assert!(preview.json_preview.contains("arm-none-eabi.cmake"));
            assert!(!ws_dir.join("CMakePresets.json").exists());
        });

        // Confirm write -> creates CMakePresets.json and reloads presets
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.confirm_write_minimal_cmake_presets(window, cx);
            });
        });
        pump_until(vcx, 800, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.is_writing_cmake_presets()
                    && !wb.is_cmake_inspecting()
                    && wb.selected_cmake_preset() == Some("Debug")
            })
        });

        // Structurally merge Release preset without overwriting Debug
        VisualTestContext::update(vcx, |_window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.preview_minimal_cmake_presets("Release", "Release", cx);
            });
        });
        workbench.read_with(vcx, |wb, _| {
            let preview = wb
                .cmake_preset_draft_preview()
                .expect("merge preview must exist");
            assert!(preview.will_merge_existing);
            assert_eq!(preview.preserved_existing_presets, vec!["Debug"]);
        });
        let presets_path = ws_dir.join("CMakePresets.json");
        let external_contents = std::fs::read_to_string(&presets_path).unwrap().replace(
            "\"version\": 6",
            "\"version\": 6, \"vendor\": {\"external\": true}",
        );
        std::fs::write(&presets_path, &external_contents).unwrap();
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.confirm_write_minimal_cmake_presets(window, cx);
            });
        });
        pump_until(vcx, 800, |vcx| {
            workbench.read_with(vcx, |wb, _| !wb.is_writing_cmake_presets())
        });
        assert_eq!(
            std::fs::read_to_string(&presets_path).unwrap(),
            external_contents
        );
        workbench.read_with(vcx, |wb, _| {
            let fresh = wb.cmake_preset_draft_preview().expect("refreshed preview");
            assert_eq!(
                fresh.source_contents.as_deref(),
                Some(external_contents.as_str())
            );
            assert!(fresh.json_preview.contains("external"));
            assert_eq!(
                wb.cmake_project.last_configure_error.as_deref(),
                Some(pinara_core::tr!(
                    "workbench.build.cmake_presets_changed_refreshed"
                ))
            );
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.confirm_write_minimal_cmake_presets(window, cx);
            });
        });
        pump_until(vcx, 800, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.is_writing_cmake_presets()
                    && !wb.is_cmake_inspecting()
                    && wb
                        .cmake_preset_catalog()
                        .is_some_and(|c| c.find_configure_preset("Release").is_some())
            })
        });

        assert!(
            std::fs::read_to_string(&presets_path)
                .unwrap()
                .contains("external")
        );

        // Configure generated Debug preset with real CMake 4.4.2 and verify File API target
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.trust_and_configure_cmake(window, cx));
        });
        pump_until(vcx, 2000, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.is_cmake_configuring() && wb.cmake_file_api_snapshot().is_some()
            })
        });
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(
                wb.selected_cmake_target().map(|t| t.name.as_str()),
                Some("pinara_minimal.elf")
            );
        });

        let _ = std::fs::remove_dir_all(&ws_dir);
        let _ = std::fs::remove_dir_all(&config_dir);
    }

    #[gpui_kit::test]
    fn b02_real_build_trust_gate_unsaved_autosave_incremental_and_failure_preserves_last_success(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        let runtime = EngineRuntime::new().expect("engine runtime");
        let ws_dir = unique_test_dir("b02-build");
        let config_dir = unique_test_dir("b02-cfg");
        let artifact_dir = unique_test_dir("b02-rec-art");
        write_stm32_minimal_fixture(&ws_dir, true);
        let main_c_path = ws_dir.join("main.c");

        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            PinaraWorkbench::new_with_config(
                runtime,
                Some(ws_dir.clone()),
                Some(main_c_path.clone()),
                WorkbenchConfig {
                    config_dir: Some(config_dir.clone()),
                    artifact_cache_dir: Some(artifact_dir.clone()),
                    auto_probe_tools_on_startup: true,
                    ..WorkbenchConfig::default()
                },
                window,
                cx,
            )
        });

        pump_until(vcx, 1200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.cmake_preset_catalog().is_some()
                    && !wb.is_cmake_inspecting()
                    && wb.tools_probe_report().is_some()
                    && !wb.is_tools_probing()
                    && wb.document_meta().is_some()
            })
        });

        // 1) Untrusted workspace: triggering Build must be blocked by trust gate (no build/ created)
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.trigger_build(BuildActionKind::Build, window, cx);
            });
        });
        vcx.run_until_parked();
        let _ = VisualTestContext::update(vcx, |window, cx| window.draw(cx));

        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.workspace_trust_state(), WorkspaceTrustState::Untrusted);
            assert_eq!(wb.build_trust_gate_pending(), Some(BuildActionKind::Build));
            assert!(!wb.is_building());
            assert!(!ws_dir.join("build").exists());
            assert_eq!(
                wb.build_unsaved_policy(),
                UnsavedFilesPolicy::SaveWorkspaceModified
            );
            assert!(wb.build_parallel_jobs() >= 1 && wb.build_parallel_jobs() <= 4);
        });

        // 2) Edit main.c (dirty buffer) -> trust_and_run_build auto-saves main.c BEFORE compiling
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let ed = wb.editor_adapter().entity().clone();
                ed.update(cx, |state, cx| {
                    state.replace_and_mark_text_in_range(None, "draft", None, window, cx);
                });
                wb.trust_and_run_build(BuildActionKind::Build, window, cx);
                assert!(!wb.is_building());
                assert!(matches!(
                    &wb.last_build_run().unwrap().status,
                    BuildStatus::Failed { kind: BuildFailureKind::UnsavedSaveFailed, headline }
                        if headline.contains("main.c") && (headline.contains("预编辑") || headline.contains("IME"))
                ));
                ed.update(cx, |state, cx| {
                    state.replace_text_in_range(None, "/* b02 autosave marker */\n", window, cx);
                });
            });
        });
        vcx.run_until_parked();
        workbench.read_with(vcx, |wb, _| {
            assert!(
                wb.document_meta().expect("main.c meta").is_dirty(),
                "main.c must be dirty before triggering build"
            );
        });

        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.trust_and_run_build(BuildActionKind::Build, window, cx);
                assert!(wb.build_panel.pending_build_after_save.is_some());
                wb.editor_adapter().entity().update(cx, |state, cx| {
                    state.replace_text_in_range(None, "/* edited during save */\n", window, cx);
                });
            });
        });
        pump_until(vcx, 2500, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.is_building() && wb.last_build_run().is_some()
            })
        });
        let _ = VisualTestContext::update(vcx, |window, cx| window.draw(cx));

        // Verify auto-save flushed the edit to disk and first build produced a valid ARM ELF
        let saved_main_c = std::fs::read_to_string(&main_c_path).expect("read saved main.c");
        assert!(saved_main_c.contains("b02 autosave marker"));
        assert!(saved_main_c.contains("edited during save"));

        let first_elf_path = workbench.read_with(vcx, |wb, _| {
            assert!(!wb.document_meta().expect("main.c meta").is_dirty());
            let run = wb.last_build_run().expect("first build run");
            assert!(
                run.status.is_success(),
                "first build must succeed, got {:?}",
                run.status
            );
            assert!(run.configured_this_run);
            assert!(wb.success_notice.is_some());
            let elf = run.verified_elf.as_ref().expect("verified ARM ELF");
            assert_eq!(elf.machine_name, "ARM");
            assert!(elf.path.is_file());
            assert!(wb.last_successful_build().is_some());
            assert!(!wb.build_log_buffer().is_empty());
            elf.path.clone()
        });

        // Build requested while selection formatting is in flight waits for its edit and save.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let doc_id = wb.tab_strip.active_id().unwrap();
                let lang = wb.tabs[&doc_id].editor.language_id().to_string();
                wb.settings_ui.config.format_commands.insert(lang, r#"powershell.exe -NoProfile -Command "Start-Sleep -Milliseconds 100; [Console]::Write('/* formatted before build */')""#.into());
                wb.tabs[&doc_id].editor.entity().update(cx, |state, cx| {
                    let text = state.text().to_string();
                    let start = text.find("/* b02 autosave marker */").unwrap();
                    state.set_selected_range(start..start + "/* b02 autosave marker */".len(), cx);
                });
                wb.format_active_selection(window, cx);
                assert!(wb.format_tasks.contains_key(&doc_id));
                wb.trigger_build(BuildActionKind::Build, window, cx);
                assert!(wb.build_panel.pending_save_doc_ids.contains(&doc_id));
            });
        });
        pump_until(vcx, 2000, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.build_panel.pending_build_after_save.is_none()
                    && !wb.is_building()
                    && wb
                        .last_build_run()
                        .is_some_and(|run| !run.configured_this_run && run.status.is_success())
            })
        });
        assert!(
            std::fs::read_to_string(&main_c_path)
                .unwrap()
                .contains("/* formatted before build */")
        );

        // Second incremental build skips configure and succeeds even with unchanged ELF mtime
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.trigger_build(BuildActionKind::Build, window, cx);
            });
        });
        pump_until(vcx, 2000, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.is_building()
                    && wb
                        .last_build_run()
                        .is_some_and(|r| !r.configured_this_run && r.status.is_success())
            })
        });
        workbench.read_with(vcx, |wb, _| {
            let run = wb.last_build_run().expect("incremental run");
            assert!(run.status.is_success());
            assert!(!run.configured_this_run);
            assert_eq!(
                run.verified_elf.as_ref().and_then(|e| e.mtime_changed),
                Some(false)
            );
        });

        // 4) Introduce real C compile error in editor -> auto-saves, fails with CompileFailed,
        //    AND preserves `last_successful_build` intact!
        let prev_task_id =
            workbench.read_with(vcx, |wb, _| wb.last_build_run().expect("prev run").task_id);
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let ed = wb.editor_adapter().entity().clone();
                ed.update(cx, |state, cx| {
                    state.replace_text_in_range(None, "\nint b02_syntax_err = ;\n", window, cx);
                });
            });
        });
        vcx.run_until_parked();

        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.trigger_build(BuildActionKind::Build, window, cx);
            });
        });
        pump_until(vcx, 2000, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.is_building()
                    && wb
                        .last_build_run()
                        .is_some_and(|r| r.task_id != prev_task_id)
            })
        });

        // Exercise error-filter rendering and bottom panel draw
        VisualTestContext::update(vcx, |_window, cx| {
            workbench.update(cx, |wb, cx| wb.toggle_build_errors_only(cx));
        });
        let _ = VisualTestContext::update(vcx, |window, cx| window.draw(cx));

        workbench.read_with(vcx, |wb, _| {
            let run = wb.last_build_run().expect("failed run");
            assert!(
                matches!(
                    run.status,
                    BuildStatus::Failed {
                        kind: BuildFailureKind::CompileFailed,
                        ..
                    }
                ),
                "expected CompileFailed, got {:?}",
                run.status
            );
            if let BuildStatus::Failed { headline, .. } = &run.status {
                assert!(
                    wb.notices
                        .latest_error()
                        .is_some_and(|msg| msg.contains(headline))
                );
            }
            let logs = wb.build_log_buffer().joined_text();
            assert!(
                logs.contains("error:"),
                "compiler error output must be captured in build log buffer"
            );
            let preserved = wb
                .last_successful_build()
                .expect("last successful build must be preserved after failure");
            assert!(preserved.status.is_success());
            assert_eq!(
                preserved.verified_elf.as_ref().map(|e| &e.path),
                Some(&first_elf_path)
            );
            // B-03: failure keeps the pinned, hash-verified snapshot of the last success.
            let artifact = preserved.artifact.as_ref().expect("preserved artifact");
            assert!(run.artifact.is_none());
            assert!(artifact.snapshot_elf_path.starts_with(&artifact_dir));
            assert_eq!(
                wb.build_panel.artifact_pin.as_ref().map(|p| p.sha256()),
                Some(artifact.elf_sha256.as_str())
            );
            wb.artifact_store.verify_snapshot_sync(artifact).unwrap();
        });

        let _ = std::fs::remove_dir_all(&ws_dir);
        let _ = std::fs::remove_dir_all(&config_dir);
        let _ = std::fs::remove_dir_all(&artifact_dir);
    }

    #[cfg(windows)]
    #[gpui_kit::test]
    fn b02_build_cancel_and_preset_switch_cancels_active_build(cx: &mut TestAppContext) {
        use pinara_engine::platform::windows::is_process_alive;

        cx.background_executor.allow_parking();
        let runtime = EngineRuntime::new().expect("engine runtime");
        let ws_dir = unique_test_dir("b02-cancel");
        let config_dir = unique_test_dir("b02-cancel-cfg");
        let artifact_dir = unique_test_dir("b02-cancel-rec-art");
        write_stm32_minimal_fixture(&ws_dir, true);

        let pid_file = ws_dir.join("gc_pid.txt");
        let pid_file_escaped = pid_file.display().to_string().replace('\'', "''");
        std::fs::write(
            ws_dir.join("slow_step.ps1"),
            format!(
                "$gc = Start-Process -FilePath powershell.exe -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 60' -PassThru -WindowStyle Hidden\nSet-Content -Path '{pid_file_escaped}' -Value $gc.Id -Encoding ASCII\nWrite-Output ('UI_BUILD_GC_PID=' + $gc.Id)\n[Console]::Out.Flush()\nStart-Sleep -Seconds 60\n"
            ),
        )
        .unwrap();
        let mut cmakelists = std::fs::read_to_string(ws_dir.join("CMakeLists.txt")).unwrap();
        cmakelists.push_str(
            "\nadd_custom_target(ui_slow_cancel_probe\n  COMMAND powershell.exe -NoProfile -ExecutionPolicy Bypass -File \"${CMAKE_CURRENT_SOURCE_DIR}/slow_step.ps1\"\n  USES_TERMINAL\n)\nadd_dependencies(pinara_minimal.elf ui_slow_cancel_probe)\n",
        );
        std::fs::write(ws_dir.join("CMakeLists.txt"), cmakelists).unwrap();

        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            PinaraWorkbench::new_with_config(
                runtime,
                Some(ws_dir.clone()),
                None,
                WorkbenchConfig {
                    config_dir: Some(config_dir.clone()),
                    artifact_cache_dir: Some(artifact_dir.clone()),
                    auto_probe_tools_on_startup: true,
                    ..WorkbenchConfig::default()
                },
                window,
                cx,
            )
        });

        pump_until(vcx, 1200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.cmake_preset_catalog().is_some()
                    && !wb.is_cmake_inspecting()
                    && wb.tools_probe_report().is_some()
                    && !wb.is_tools_probing()
            })
        });

        // 1) Start build and wait until grandchild PID appears
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.trust_and_run_build(BuildActionKind::ConfigureAndBuild, window, cx);
            });
        });
        pump_until(vcx, 2000, |_vcx| {
            std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
                .is_some()
        });
        let gc_pid_1 = std::fs::read_to_string(&pid_file)
            .expect("gc_pid.txt must exist")
            .trim()
            .parse::<u32>()
            .expect("valid pid 1");
        assert!(is_process_alive(gc_pid_1), "grandchild 1 should be alive");

        // Cancel build -> immediate UI response + Windows Job Object kills grandchild
        VisualTestContext::update(vcx, |_window, cx| {
            workbench.update(cx, |wb, cx| wb.cancel_build(cx));
        });
        vcx.run_until_parked();
        let _ = VisualTestContext::update(vcx, |window, cx| window.draw(cx));

        workbench.read_with(vcx, |wb, _| {
            assert!(!wb.is_building());
            assert!(matches!(wb.build_status(), BuildStatus::Cancelled { .. }));
        });
        pump_until(vcx, 400, |_vcx| !is_process_alive(gc_pid_1));
        assert!(
            !is_process_alive(gc_pid_1),
            "grandchild 1 (PID {gc_pid_1}) must be terminated on cancel_build"
        );

        // 2) Start another build, then switch preset -> must cancel active build & kill grandchild 2
        let _ = std::fs::remove_file(&pid_file);
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.trigger_build(BuildActionKind::Build, window, cx);
            });
        });
        pump_until(vcx, 2000, |_vcx| {
            std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
                .is_some()
        });
        let gc_pid_2 = std::fs::read_to_string(&pid_file)
            .expect("gc_pid.txt 2 must exist")
            .trim()
            .parse::<u32>()
            .expect("valid pid 2");
        assert!(is_process_alive(gc_pid_2), "grandchild 2 should be alive");

        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.select_cmake_preset("Release".to_string(), window, cx);
            });
        });
        vcx.run_until_parked();

        workbench.read_with(vcx, |wb, _| {
            assert!(!wb.is_building());
            assert_eq!(wb.selected_cmake_preset(), Some("Release"));
            assert!(matches!(wb.build_status(), BuildStatus::Cancelled { .. }));
        });
        pump_until(vcx, 400, |_vcx| !is_process_alive(gc_pid_2));
        assert!(
            !is_process_alive(gc_pid_2),
            "grandchild 2 (PID {gc_pid_2}) must be terminated when switching preset"
        );

        let _ = std::fs::remove_dir_all(&ws_dir);
        let _ = std::fs::remove_dir_all(&config_dir);
        let _ = std::fs::remove_dir_all(&artifact_dir);
    }

    #[gpui_kit::test]
    fn b04_real_compile_diagnostic_navigation_chinese_space_path_and_workspace_switch(
        cx: &mut TestAppContext,
    ) {
        use pinara_core::{DiagnosticPhase, DiagnosticSeverity, DiagnosticSource};

        cx.background_executor.allow_parking();
        let runtime = EngineRuntime::new().expect("engine runtime");
        let ws_dir = unique_test_dir("b04 诊断 空格");
        let other_ws_dir = unique_test_dir("b04 切换 工程");
        let config_dir = unique_test_dir("b04-cfg");
        let artifact_dir = unique_test_dir("b04-art");
        write_stm32_minimal_fixture(&ws_dir, true);
        std::fs::create_dir_all(&other_ws_dir).unwrap();

        let sub_dir = ws_dir.join("sub dir");
        std::fs::create_dir_all(&sub_dir).unwrap();
        let helper_path = sub_dir.join("helper.h");
        let broken_line =
            "/* 中文 😀 */ static inline int broken_fn(void) { return b04_undef_symbol; }";
        std::fs::write(&helper_path, format!("#pragma once\n{broken_line}\n")).unwrap();

        let main_c_path = ws_dir.join("main.c");
        std::fs::write(
            &main_c_path,
            "#include \"sub dir/helper.h\"\nint main(void) { return broken_fn(); }\n",
        )
        .unwrap();

        // Open ONLY main.c initially (helper.h is NOT yet open in tabs)
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            PinaraWorkbench::new_with_config(
                runtime,
                Some(ws_dir.clone()),
                Some(main_c_path.clone()),
                WorkbenchConfig {
                    config_dir: Some(config_dir.clone()),
                    artifact_cache_dir: Some(artifact_dir.clone()),
                    auto_probe_tools_on_startup: true,
                    ..WorkbenchConfig::default()
                },
                window,
                cx,
            )
        });

        pump_until(vcx, 1500, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.cmake_preset_catalog().is_some()
                    && !wb.is_cmake_inspecting()
                    && wb.tools_probe_report().is_some()
                    && !wb.is_tools_probing()
                    && wb.document_meta().is_some()
            })
        });

        // Trust and run real CMake + Ninja + Arm-GCC build -> fails with compile error in helper.h
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.trust_and_run_build(BuildActionKind::Build, window, cx);
            });
        });
        pump_until(vcx, 2500, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.is_building() && wb.last_build_run().is_some()
            })
        });

        // Switch to Problems panel & draw to verify Windows Debug render stack & UI layout
        VisualTestContext::update(vcx, |_window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.open_results_tab(ResultsTab::Problems, cx);
            });
        });
        let _ = VisualTestContext::update(vcx, |window, cx| window.draw(cx));

        workbench.read_with(vcx, |wb, _| {
            let diags = wb.build_diagnostics();
            assert!(
                diags.error_count() >= 1,
                "expected at least 1 compile error diagnostic, got {:?}",
                diags.items
            );
            let err = diags
                .items
                .iter()
                .find(|d| {
                    d.source == DiagnosticSource::Compiler
                        && d.phase == DiagnosticPhase::Compile
                        && d.severity == DiagnosticSeverity::Error
                })
                .expect("compiler error diagnostic");
            assert!(err.is_navigable(), "diagnostic must be navigable: {err:?}");
            assert_eq!(
                FilePathKey::from_path(err.resolved_path.as_ref().unwrap()),
                FilePathKey::from_path(&helper_path)
            );
        });

        // Trigger F8-equivalent navigation -> must asynchronously open `模块 目录/helper.h` and jump to exact line & column!
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.navigate_next_diagnostic(true, window, cx);
            });
        });
        pump_until(vcx, 1200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.has_pending_diagnostic_navigation()
                    && wb.document_meta().is_some_and(|m| {
                        FilePathKey::from_path(&m.path) == FilePathKey::from_path(&helper_path)
                    })
            })
        });
        let _ = VisualTestContext::update(vcx, |window, cx| window.draw(cx));

        workbench.read_with(vcx, |wb, cx| {
            let meta = wb.document_meta().expect("helper.h must be active tab");
            assert_eq!(
                FilePathKey::from_path(&meta.path),
                FilePathKey::from_path(&helper_path)
            );
            let editor = wb.editor_adapter();
            assert!(
                editor.diagnostic_count(cx) >= 1,
                "opened helper.h must receive inline diagnostic underlines"
            );
            let pos = editor.cursor_position(cx);
            assert_eq!(pos.line, 1, "cursor must land on 0-based line 1 (1-based line 2)");
            let slice_at_cursor: String = broken_line
                .chars()
                .skip(pos.character as usize)
                .take(16)
                .collect();
            assert_eq!(
                slice_at_cursor, "b04_undef_symbol",
                "cursor after CJK+emoji comment must land exactly on b04_undef_symbol (pos={pos:?}, got `{slice_at_cursor}`)"
            );
        });

        // Switch workspace -> zero stale diagnostics remain in Problems panel or open editors!
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.open_folder(other_ws_dir.clone(), window, cx);
            });
        });
        vcx.run_until_parked();
        workbench.read_with(vcx, |wb, cx| {
            assert!(
                wb.build_diagnostics().is_empty(),
                "switching workspace must clear previous project diagnostics"
            );
            assert_eq!(
                wb.editor_adapter().diagnostic_count(cx),
                0,
                "switching workspace must clear inline editor diagnostics"
            );
        });

        let _ = std::fs::remove_dir_all(&ws_dir);
        let _ = std::fs::remove_dir_all(&other_ws_dir);
        let _ = std::fs::remove_dir_all(&config_dir);
        let _ = std::fs::remove_dir_all(&artifact_dir);
    }

    #[gpui_kit::test]
    fn l02_editor_adapter_bridges_unicode_lsp_positions_incremental_edits_and_ime_guard(
        cx: &mut TestAppContext,
    ) {
        use gpui_kit::EntityInputHandler as _;
        use gpui_kit::base::input::InputEditsEvent;
        use gpui_kit::component::input::Undo;
        use pinara_core::{
            LspDocumentSyncTracker, LspOpenDocument, LspPosition, LspPositionEncoding, LspRange,
            LspSessionId, LspSyncNotification, LspTargetStamp, LspTextDocumentSyncCapabilities,
            WorkspaceEpoch, WorkspaceId, apply_lsp_content_change,
        };
        use std::cell::RefCell;
        use std::rc::Rc;

        cx.background_executor.allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_shortcuts(cx);
        });

        let dir = std::env::temp_dir().join(format!(
            "pinara_l02_editor_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("unicode_main.c");
        let initial = "/* 中文 😀 */ int led_count = 0;\n\tint next_val = 1;\n";
        std::fs::write(&file, initial.as_bytes()).unwrap();

        let runtime = EngineRuntime::new().expect("engine runtime");
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                None,
                Some(file.clone()),
                test_config(&dir),
                window,
                cx,
            )
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.document_meta().is_some())
        });

        let doc_id = workbench.read_with(vcx, |wb, _| wb.document_meta().unwrap().id);

        // 1. Verify UTF-16 vs UTF-8 vs UTF-32 position conversion on real EditorState after CJK + emoji.
        // Line 0: `/* 中文 😀 */ int led_count = 0;`
        // `led_count` starts at char index 15, UTF-16 col 16 (emoji = 2 units), UTF-8 byte col 22.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let landed = wb.editor_adapter().jump_to_lsp_position(
                    LspPosition::new(0, 16),
                    LspPositionEncoding::Utf16,
                    window,
                    cx,
                );
                assert_eq!(landed.line, 0);
                assert_eq!(landed.character, 15);
                assert_eq!(
                    wb.editor_adapter()
                        .cursor_lsp_position(LspPositionEncoding::Utf16, cx),
                    LspPosition::new(0, 16)
                );
                assert_eq!(
                    wb.editor_adapter()
                        .cursor_lsp_position(LspPositionEncoding::Utf8, cx),
                    LspPosition::new(0, 22)
                );
                assert_eq!(
                    wb.editor_adapter()
                        .cursor_lsp_position(LspPositionEncoding::Utf32, cx),
                    LspPosition::new(0, 15)
                );

                let range = wb.editor_adapter().lsp_range_to_editor_positions(
                    LspRange::new(LspPosition::new(0, 16), LspPosition::new(0, 25)),
                    LspPositionEncoding::Utf16,
                    cx,
                );
                assert_eq!(range.start.character, 15);
                assert_eq!(range.end.character, 24);
            });
        });

        // 2. Wire real EditorState InputEditsEvent -> LspDocumentSyncTracker (UTF-16) and verify:
        //    (a) uncommitted IME preedit emits ZERO didChange and is BLOCKED from saving;
        //    (b) committed IME text + undo replay byte-for-byte on a simulated server buffer.
        let tracker = Rc::new(RefCell::new(LspDocumentSyncTracker::new(
            LspTargetStamp {
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                session_id: LspSessionId(1),
                target_key: Some("l02-ui-test".to_string()),
            },
            LspPositionEncoding::Utf16,
            LspTextDocumentSyncCapabilities::default(),
        )));
        let server_mirror = Rc::new(RefCell::new(String::new()));
        let change_count = Rc::new(RefCell::new(0usize));
        {
            let (_, open_notifs) = tracker.borrow_mut().open_document(LspOpenDocument {
                document_id: doc_id,
                path: file.clone(),
                encoding: TextEncoding::Utf8 { bom: false },
                document_version: 0,
                text: initial.to_string(),
                language_id_override: None,
            });
            if let LspSyncNotification::DidOpen { text, .. } = &open_notifs[0] {
                *server_mirror.borrow_mut() = text.clone();
            }
        }

        let version_counter = Rc::new(RefCell::new(0u64));
        let tracker_sub = tracker.clone();
        let mirror_sub = server_mirror.clone();
        let count_sub = change_count.clone();
        let ver_sub = version_counter.clone();
        let _edits_sub = VisualTestContext::update(vcx, |_, cx| {
            let editor = workbench.read(cx).editor_adapter().entity().clone();
            cx.subscribe(&editor, move |editor, event: &InputEditsEvent, cx| {
                let edits = EditorAdapter::input_edits_event_to_byte_edits(event);
                let snapshot = editor.read(cx).text().to_string();
                let mut ver = ver_sub.borrow_mut();
                *ver += 1;
                if let Some(LspSyncNotification::DidChange {
                    content_changes, ..
                }) =
                    tracker_sub
                        .borrow_mut()
                        .apply_byte_edits(doc_id, *ver, &edits, Some(&snapshot))
                {
                    *count_sub.borrow_mut() += 1;
                    let mut mirror = mirror_sub.borrow_mut();
                    for c in &content_changes {
                        apply_lsp_content_change(&mut mirror, c, LspPositionEncoding::Utf16);
                    }
                }
            })
        });

        // Start IME preedit ("zhongwen") WITHOUT committing.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let editor = wb.editor_adapter().entity().clone();
                editor.update(cx, |state, cx| {
                    state.focus(window, cx);
                    let end = state.text().len();
                    state.set_selected_range(end..end, cx);
                    state.replace_and_mark_text_in_range(None, "zhongwen", None, window, cx);
                });
                assert!(
                    wb.editor_adapter().is_composing(cx),
                    "editor must report active IME composition"
                );
                // Attempt to save during uncommitted IME preedit -> must be blocked!
                wb.save_current(window, cx);
            });
        });
        vcx.run_until_parked();

        assert_eq!(
            *change_count.borrow(),
            0,
            "uncommitted IME preedit must NOT emit LSP didChange"
        );
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            initial,
            "uncommitted IME preedit must NOT be written to disk on save"
        );
        workbench.read_with(vcx, |wb, _| {
            assert!(
                wb.status_notice
                    == pinara_core::tr!("workbench.interaction.status_save_blocked_ime"),
                "status notice must inform user to commit/cancel IME before saving"
            );
        });

        // Now commit Chinese + emoji text and then undo once.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let editor = wb.editor_adapter().entity().clone();
                editor.update(cx, |state, cx| {
                    state.replace_text_in_range(None, "// 已提交 🚀\n", window, cx);
                });
                assert!(!wb.editor_adapter().is_composing(cx));
            });
        });
        vcx.run_until_parked();

        let text_after_commit =
            workbench.read_with(vcx, |wb, cx| wb.editor_adapter().snapshot_text(cx));
        assert!(text_after_commit.contains("// 已提交 🚀\n"));
        assert_eq!(
            *server_mirror.borrow(),
            text_after_commit,
            "LSP server mirror must match editor Rope byte-for-byte after IME commit"
        );
        assert_eq!(*change_count.borrow(), 1);

        // Undo committed edit -> incremental didChange replays back to initial text.
        VisualTestContext::update(vcx, |window, cx| {
            window.dispatch_action(Box::new(Undo), cx);
        });
        vcx.run_until_parked();
        let text_after_undo =
            workbench.read_with(vcx, |wb, cx| wb.editor_adapter().snapshot_text(cx));
        assert_eq!(text_after_undo, initial);
        assert_eq!(
            *server_mirror.borrow(),
            text_after_undo,
            "LSP server mirror must match editor Rope byte-for-byte after Undo"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui_kit::test]
    fn l03_workbench_lsp_lifecycle_dual_source_diagnostics_completion_hover_definition_and_restart(
        cx: &mut TestAppContext,
    ) {
        use gpui_kit::base::input::Position;
        use pinara_core::{
            BuildDiagnostic, DiagnosticPhase, DiagnosticSeverity, DiagnosticSource,
            LspProcessConfig, path_to_file_uri,
        };

        cx.background_executor.allow_parking();
        let runtime = EngineRuntime::new().expect("engine runtime");
        let ws_dir = unique_test_dir("l03-ui-ws1");
        let ws2_dir = unique_test_dir("l03-ui-ws2");
        let inc_dir = ws_dir.join("Inc");
        std::fs::create_dir_all(&inc_dir).expect("create Inc");

        let main_c = ws_dir.join("main.c");
        let board_h = inc_dir.join("board.h");
        // Line 0 of board.h: "// 头文件🚀 void board_led_init(void);\n"
        // Chars before `board_led_init`: "// 头文件🚀 void " -> 12 chars, UTF-16 code units = 13
        std::fs::write(
            &board_h,
            "// 头文件🚀 void board_led_init(void);\n#define BOARD_LED_PIN 5\n",
        )
        .expect("write board.h");
        // Line 0 of main.c: "// 中文🚀 bad_sym();\nHAL_\n"
        // Chars before `bad_sym`: 7 chars, UTF-16 code units = 8
        let initial_main = "// 中文🚀 bad_sym();\nHAL_\n";
        std::fs::write(&main_c, initial_main).expect("write main.c");
        std::fs::write(ws2_dir.join("other.c"), "int other(void) { return 0; }\n")
            .expect("write other.c");

        let mock_script = ws_dir.join("mock_ui_l03_server.ps1");
        std::fs::write(
            &mock_script,
            r#"
param([string]$BoardUri = '')
$ErrorActionPreference = 'Stop'
$stdin = [Console]::OpenStandardInput()
$stdout = [Console]::OpenStandardOutput()
$stderr = [Console]::Error
$utf8 = New-Object System.Text.UTF8Encoding($false)

function Read-ExactBytes([System.IO.Stream]$stream, [int]$count) {
    $buf = New-Object byte[] $count
    $offset = 0
    while ($offset -lt $count) {
        $n = $stream.Read($buf, $offset, $count - $offset)
        if ($n -le 0) { return $null }
        $offset += $n
    }
    return $buf
}

function Read-LspMessage([System.IO.Stream]$stream) {
    $headerBytes = New-Object 'System.Collections.Generic.List[byte]'
    while ($true) {
        $b = $stream.ReadByte()
        if ($b -lt 0) { return $null }
        $headerBytes.Add([byte]$b)
        $c = $headerBytes.Count
        if ($c -ge 4 -and $headerBytes[$c-4] -eq 13 -and $headerBytes[$c-3] -eq 10 -and $headerBytes[$c-2] -eq 13 -and $headerBytes[$c-1] -eq 10) {
            break
        }
    }
    $headerText = [System.Text.Encoding]::ASCII.GetString($headerBytes.ToArray())
    $contentLength = -1
    foreach ($line in ($headerText -split "`r`n")) {
        if ($line -match '^(?i)Content-Length:\s*(\d+)\s*$') { $contentLength = [int]$Matches[1] }
    }
    $bodyBytes = Read-ExactBytes $stream $contentLength
    if ($null -eq $bodyBytes) { return $null }
    return ($utf8.GetString($bodyBytes) | ConvertFrom-Json)
}

function Write-LspObject([System.IO.Stream]$stream, $obj) {
    $json = $obj | ConvertTo-Json -Compress -Depth 16
    $body = $utf8.GetBytes($json)
    $hdr = [System.Text.Encoding]::ASCII.GetBytes("Content-Length: $($body.Length)`r`n`r`n")
    $stream.Write($hdr, 0, $hdr.Length)
    $stream.Write($body, 0, $body.Length)
    $stream.Flush()
}

function Resolve-Utf16Index([string]$docText, [int]$line, [int]$character) {
    $lines = $docText.Split([char]10)
    if ($line -ge $lines.Length) { return $docText.Length }
    $idx = 0
    for ($i = 0; $i -lt $line; $i++) { $idx += $lines[$i].Length + 1 }
    return $idx + [Math]::Min($character, $lines[$line].Length)
}

function Publish-Diags($doc) {
    $diags = @()
    $lines = $doc.text.Split([char]10)
    for ($ln = 0; $ln -lt $lines.Length; $ln++) {
        $pos = $lines[$ln].IndexOf('bad_sym')
        if ($pos -ge 0) {
            $diags += @{
                range = @{
                    start = @{ line = $ln; character = $pos }
                    end   = @{ line = $ln; character = ($pos + 7) }
                }
                severity = 1
                code = 'undeclared_var_use'
                source = 'clang'
                message = "use of undeclared identifier 'bad_sym'"
            }
        }
    }
    Write-LspObject $stdout @{
        jsonrpc = '2.0'
        method = 'textDocument/publishDiagnostics'
        params = @{ uri = $doc.uri; version = $doc.version; diagnostics = $diags }
    }
}

$docs = @{}
while ($true) {
    $msg = Read-LspMessage $stdin
    if ($null -eq $msg) { break }
    $hasMethod = $null -ne $msg.PSObject.Properties['method']
    if (-not $hasMethod) {
        if ($msg.id -eq 777) {
            Write-LspObject $stdout @{
                jsonrpc = '2.0'; method = '$/progress'
                params = @{ token = 'idx'; value = @{ kind = 'begin'; title = 'indexing'; percentage = 50 } }
            }
            Write-LspObject $stdout @{
                jsonrpc = '2.0'; method = '$/progress'
                params = @{ token = 'idx'; value = @{ kind = 'end' } }
            }
        }
        continue
    }
    $m = [string]$msg.method
    if ($m -eq 'initialize') {
        $stderr.WriteLine('ui-mock-clangd: ready')
        $stderr.Flush()
        Write-LspObject $stdout @{
            jsonrpc = '2.0'; id = $msg.id
            result = @{
                serverInfo = @{ name = 'mock-ui-clangd'; version = '19.1.0' }
                capabilities = @{
                    positionEncoding = 'utf-16'
                    textDocumentSync = @{ openClose = $true; change = 2; save = $true }
                    completionProvider = @{ triggerCharacters = @('.', '>', ':') }
                    hoverProvider = $true
                    definitionProvider = $true
                }
            }
        }
    }
    elseif ($m -eq 'initialized') {
        Write-LspObject $stdout @{
            jsonrpc = '2.0'; id = 777; method = 'window/workDoneProgress/create'
            params = @{ token = 'idx' }
        }
    }
    elseif ($m -eq 'textDocument/didOpen') {
        $td = $msg.params.textDocument
        $uri = [string]$td.uri
        $docs[$uri] = @{ uri = $uri; version = [int]$td.version; text = [string]$td.text }
        Publish-Diags $docs[$uri]
    }
    elseif ($m -eq 'textDocument/didChange') {
        $td = $msg.params.textDocument
        $uri = [string]$td.uri
        if ($docs.ContainsKey($uri)) {
            $doc = $docs[$uri]
            $doc.version = [int]$td.version
            foreach ($chg in @($msg.params.contentChanges)) {
                $hasRange = $null -ne $chg.PSObject.Properties['range']
                if ($hasRange -and $null -ne $chg.range) {
                    $r = $chg.range
                    $sIdx = Resolve-Utf16Index $doc.text ([int]$r.start.line) ([int]$r.start.character)
                    $eIdx = Resolve-Utf16Index $doc.text ([int]$r.end.line) ([int]$r.end.character)
                    $doc.text = $doc.text.Substring(0, $sIdx) + [string]$chg.text + $doc.text.Substring($eIdx)
                } else {
                    $doc.text = [string]$chg.text
                }
            }
            if ($doc.text.Contains('CRASH_NOW')) {
                $stderr.WriteLine('ui-mock-clangd: simulated crash')
                $stderr.Flush()
                exit 99
            }
            Publish-Diags $doc
        }
    }
    elseif ($m -eq 'textDocument/completion') {
        $pos = $msg.params.position
        $ln = [int]$pos.line
        $ch = [int]$pos.character
        Write-LspObject $stdout @{
            jsonrpc = '2.0'; id = $msg.id
            result = @{
                isIncomplete = $false
                items = @(
                    @{
                        label = 'HAL_GPIO_TogglePin'
                        kind = 3
                        detail = 'void (GPIO_TypeDef *, uint16_t)'
                        textEdit = @{
                            range = @{
                                start = @{ line = $ln; character = [Math]::Max(0, $ch - 4) }
                                end   = @{ line = $ln; character = $ch }
                            }
                            newText = 'HAL_GPIO_TogglePin'
                        }
                    }
                )
            }
        }
    }
    elseif ($m -eq 'textDocument/hover') {
        $uri = [string]$msg.params.textDocument.uri
        $pos = $msg.params.position
        $doc = $docs[$uri]
        $md = if ($null -ne $doc -and $doc.text.Contains('UNSAVED_KEEP_ME')) {
            '```c' + "`n" + 'int UNSAVED_KEEP_ME' + "`n" + '```'
        } else {
            '```c' + "`n" + 'void board_led_init(void)' + "`n" + '```'
        }
        Write-LspObject $stdout @{
            jsonrpc = '2.0'; id = $msg.id
            result = @{
                contents = @{ kind = 'markdown'; value = $md }
                range = @{
                    start = @{ line = [int]$pos.line; character = [int]$pos.character }
                    end   = @{ line = [int]$pos.line; character = ([int]$pos.character + 4) }
                }
            }
        }
    }
    elseif ($m -eq 'textDocument/definition') {
        $pos = $msg.params.position
        Write-LspObject $stdout @{
            jsonrpc = '2.0'; id = $msg.id
            result = @(
                @{
                    originSelectionRange = @{
                        start = @{ line = [int]$pos.line; character = [int]$pos.character }
                        end   = @{ line = [int]$pos.line; character = ([int]$pos.character + 7) }
                    }
                    targetUri = $BoardUri
                    targetRange = @{ start = @{ line = 0; character = 0 }; end = @{ line = 0; character = 35 } }
                    targetSelectionRange = @{ start = @{ line = 0; character = 13 }; end = @{ line = 0; character = 27 } }
                }
            )
        }
    }
    elseif ($m -eq 'shutdown') {
        Write-LspObject $stdout @{ jsonrpc = '2.0'; id = $msg.id; result = $null }
    }
    elseif ($m -eq 'exit') { exit 0 }
}
"#,
        )
        .expect("write mock ui server script");

        let board_uri = path_to_file_uri(&board_h);
        let mock_cfg = LspProcessConfig::new("powershell.exe", &ws_dir).args([
            "-NoLogo".to_string(),
            "-NoProfile".to_string(),
            "-ExecutionPolicy".to_string(),
            "Bypass".to_string(),
            "-File".to_string(),
            mock_script.to_string_lossy().into_owned(),
            "-BoardUri".to_string(),
            board_uri,
        ]);

        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            bind_shortcuts(cx);
            PinaraWorkbench::new_with_config(
                runtime,
                Some(ws_dir.clone()),
                Some(main_c.clone()),
                WorkbenchConfig {
                    config_dir: Some(unique_test_dir("l03-ui-cfg")),
                    artifact_cache_dir: Some(unique_test_dir("l03-ui-art")),
                    auto_probe_tools_on_startup: false,
                    ..WorkbenchConfig::default()
                },
                window,
                cx,
            )
        });

        pump_until(vcx, 1200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.document_meta().is_some() && wb.workspace_root_path().is_some()
            })
        });
        dismiss_initial_trust_prompt(&workbench, vcx);

        // 1) Before starting LSP, status bar honestly reports "LSP: 语法高亮可用"
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.lsp_status_bar_label(), "LSP: 语法高亮可用");
        });

        // 2) Attach real test LSP subprocess and start -> reaches Ready + publishes UTF-16 clangd diagnostic
        VisualTestContext::update(vcx, |_window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.set_test_lsp_process_override(Some(mock_cfg.clone()));
                wb.restart_lsp_server(cx);
            });
        });

        pump_until(vcx, 2500, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                *wb.lsp_lifecycle_status() == LspLifecycleStatus::Ready
                    && wb.clangd_diagnostic_count() == 1
            })
        });
        let _ = VisualTestContext::update(vcx, |window, cx| window.draw(cx));

        workbench.read_with(vcx, |wb, cx| {
            assert_eq!(wb.lsp_status_bar_label(), "LSP: 语言服务就绪");
            assert_eq!(wb.clangd_diagnostic_count(), 1);
            assert_eq!(wb.build_diagnostic_count(), 0);
            let d = &wb.build_diagnostics().items[0];
            assert_eq!(d.source, DiagnosticSource::Clangd);
            assert_eq!(d.line, Some(1));
            assert_eq!(d.column, Some(8)); // after "// 中文🚀 " -> char index 7 -> 1-based col 8
            assert_eq!(d.end_column, Some(15));
            assert_eq!(wb.editor_adapter().diagnostic_count(cx), 1);
        });

        // 3) Apply a separate GCC compiler diagnostic -> both sources coexist & filter cleanly!
        let gcc_collection = DiagnosticCollection {
            items: vec![BuildDiagnostic {
                id: 1,
                source: DiagnosticSource::Compiler,
                phase: DiagnosticPhase::Compile,
                severity: DiagnosticSeverity::Warning,
                raw_path: Some(main_c.display().to_string()),
                resolved_path: Some(main_c.clone()),
                path_exists: true,
                line: Some(2),
                column: Some(1),
                end_line: None,
                end_column: None,
                column_unit: ColumnUnit::Display,
                code: Some("-Wunused-variable".to_string()),
                message: "unused variable".to_string(),
                in_function: None,
                include_stack: Vec::new(),
                related: Vec::new(),
                memory_overflow: None,
                raw_lines: vec!["main.c:2:1: warning: unused variable".to_string()],
            }],
            has_unrecognized_failure_output: false,
        };
        VisualTestContext::update(vcx, |_window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.apply_build_diagnostics(gcc_collection, cx);
            });
        });
        workbench.read_with(vcx, |wb, cx| {
            assert_eq!(wb.build_diagnostic_count(), 1);
            assert_eq!(wb.clangd_diagnostic_count(), 1);
            assert_eq!(wb.filtered_diagnostic_count(), 2);
            assert_eq!(wb.editor_adapter().diagnostic_count(cx), 2);
        });

        VisualTestContext::update(vcx, |_window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.set_diagnostic_source_filter(DiagnosticSourceFilter::ClangdOnly, cx);
            });
        });
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.filtered_diagnostic_count(), 1);
        });
        VisualTestContext::update(vcx, |_window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.set_diagnostic_source_filter(DiagnosticSourceFilter::All, cx);
            });
        });

        // 4) Fix `bad_sym` -> `good_fn` in EditorState -> clangd diagnostic disappears, GCC stays!
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let editor = wb.editor_adapter().entity().clone();
                editor.update(cx, |state, cx| {
                    state.focus(window, cx);
                    // UTF-16 range of "bad_sym" on line 0: 8..15
                    state.replace_text_in_range(Some(8..15), "good_fn", window, cx);
                });
            });
        });
        pump_until(vcx, 2000, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.clangd_diagnostic_count() == 0)
        });
        workbench.read_with(vcx, |wb, cx| {
            assert_eq!(wb.build_diagnostic_count(), 1);
            assert_eq!(wb.clangd_diagnostic_count(), 0);
            assert_eq!(wb.editor_adapter().diagnostic_count(cx), 1);
        });

        // 5) Trigger real EditorState Hover at line 0 char 7 ("good_fn") -> hover popover opens
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let editor = wb.editor_adapter().entity().clone();
                editor.update(cx, |state, cx| {
                    state.set_cursor_position(Position::new(0, 7), window, cx);
                });
                wb.trigger_active_hover(window, cx);
            });
        });
        pump_until(vcx, 1500, |vcx| {
            workbench.read_with(vcx, |wb, cx| {
                wb.editor_adapter()
                    .entity()
                    .read(cx)
                    .hover_popover()
                    .is_some()
            })
        });

        // 6a) Typing at end of "HAL_" (line 1 char 4) populates inline gray LSP prediction
        //     asynchronously (`GPIO_TogglePin`) without opening the popup menu, and Escape dismisses it.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let editor = wb.editor_adapter().entity().clone();
                editor.update(cx, |state, cx| {
                    state.focus(window, cx);
                    state.set_cursor_position(Position::new(1, 4), window, cx);
                });
            });
        });
        vcx.simulate_keystrokes("backspace _");
        pump_until(vcx, 1500, |vcx| {
            VisualTestContext::update(vcx, |window, cx| {
                workbench
                    .read(cx)
                    .editor_adapter()
                    .inline_prediction_suffix(window, cx)
                    .as_deref()
                    == Some("GPIO_TogglePin")
            })
        });
        VisualTestContext::update(vcx, |_window, cx| {
            assert!(
                !workbench
                    .read(cx)
                    .editor_adapter()
                    .entity()
                    .read(cx)
                    .completion_menu_state()
                    .open,
                "typing identifier chars must show inline gray prediction instead of popup menu"
            );
        });
        vcx.simulate_keystrokes("escape");

        // 6b) Trigger explicit EditorState Completion (`Alt+/`) at end of "HAL_" -> menu opens & Tab confirms
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let editor = wb.editor_adapter().entity().clone();
                editor.update(cx, |state, cx| {
                    state.set_cursor_position(Position::new(1, 4), window, cx);
                });
                wb.trigger_active_completion(window, cx);
            });
        });
        pump_until(vcx, 1500, |vcx| {
            workbench.read_with(vcx, |wb, cx| {
                wb.editor_adapter()
                    .entity()
                    .read(cx)
                    .completion_menu_state()
                    .open
            })
        });
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        workbench.read_with(vcx, |wb, cx| {
            assert!(
                wb.editor_adapter()
                    .snapshot_text(cx)
                    .contains("HAL_GPIO_TogglePin"),
                "completion must replace HAL_ cleanly"
            );
        });

        // 7) Trigger real Cross-File Go to Definition (F12) -> opens Inc/board.h & lands on char col 12!
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let editor = wb.editor_adapter().entity().clone();
                editor.update(cx, |state, cx| {
                    state.set_cursor_position(Position::new(0, 7), window, cx);
                });
                wb.trigger_active_definition(window, cx);
            });
        });
        pump_until(vcx, 2000, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.active_tab_path()
                    .is_some_and(|p| p.file_name().and_then(|n| n.to_str()) == Some("board.h"))
                    && !wb.has_pending_diagnostic_navigation()
            })
        });
        workbench.read_with(vcx, |wb, cx| {
            let pos = wb.editor_adapter().cursor_position(cx);
            assert_eq!(pos.line, 0);
            // UTF-16 col 13 after "// 头文件🚀 void " (rocket is 2 UTF-16 units) -> char col 12!
            assert_eq!(pos.character, 12);
        });
        workbench.update(vcx, |wb, cx| {
            let editor = wb.editor_adapter();
            let first = editor.snapshot_text(cx).lines().next().unwrap().to_owned();
            assert!(first.contains('🚀'));
            editor.entity().update(cx, |state, cx| {
                state.set_selected_range(0..first.len() + 1, cx);
            });
            assert_eq!(editor.selection_stats(cx), (first.chars().count() + 1, 2));
        });

        // 8) Switch back to main.c, make unsaved edit + crash server -> Failed -> restart -> unsaved edit preserved!
        let main_doc_id = workbench.read_with(vcx, |wb, _| {
            wb.tab_strip.find_by_path(&main_c).expect("main.c tab")
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.activate_tab(main_doc_id, window, cx);
                let editor = wb.editor_adapter().entity().clone();
                editor.update(cx, |state, cx| {
                    let end = state.text().len();
                    state.set_selected_range(end..end, cx);
                    state.replace_text_in_range(None, "// UNSAVED_KEEP_ME CRASH_NOW\n", window, cx);
                });
            });
        });
        pump_until(vcx, 2000, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                matches!(wb.lsp_lifecycle_status(), LspLifecycleStatus::Failed { .. })
            })
        });
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.lsp_status_bar_label(), "LSP: 语言服务失败");
            assert!(wb.document_meta().expect("main.c").is_dirty());
        });

        // Edit out CRASH_NOW while crashed (still unsaved!), then restart LSP server!
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let editor = wb.editor_adapter().entity().clone();
                let current_text = editor.read(cx).text().to_string();
                let cleaned = current_text.replace(" CRASH_NOW", "");
                editor.update(cx, |state, cx| {
                    let utf16_len = state.text().to_string().encode_utf16().count();
                    state.replace_text_in_range(Some(0..utf16_len), &cleaned, window, cx);
                });
                wb.restart_lsp_server(cx);
            });
        });
        pump_until(vcx, 2500, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                *wb.lsp_lifecycle_status() == LspLifecycleStatus::Ready
            })
        });
        // Hover after restart proves restarted server has the unsaved `UNSAVED_KEEP_ME` buffer!
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let editor = wb.editor_adapter().entity().clone();
                editor.update(cx, |state, cx| {
                    state.clear_hover_state(cx);
                    state.set_cursor_position(Position::new(0, 7), window, cx);
                });
                wb.trigger_active_hover(window, cx);
            });
        });
        pump_until(vcx, 1500, |vcx| {
            workbench.read_with(vcx, |wb, cx| {
                wb.editor_adapter()
                    .entity()
                    .read(cx)
                    .hover_popover()
                    .is_some()
            })
        });
        workbench.read_with(vcx, |wb, cx| {
            let pop = wb
                .editor_adapter()
                .entity()
                .read(cx)
                .hover_popover()
                .expect("hover after restart");
            let text = match &pop.hover.contents {
                lsp_types::HoverContents::Markup(m) => m.value.clone(),
                other => format!("{other:?}"),
            };
            assert!(
                text.contains("UNSAVED_KEEP_ME"),
                "restarted server must resync unsaved edits, got: {text}"
            );
            // Verify disk file was NOT silently overwritten
            assert_eq!(std::fs::read_to_string(&main_c).unwrap(), initial_main);
        });

        // 9) Switching workspace clears all clangd diagnostics and resets status bar cleanly!
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.set_test_lsp_process_override(None);
                wb.open_folder(ws2_dir.clone(), window, cx);
            });
        });
        vcx.run_until_parked();
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.clangd_diagnostic_count(), 0);
            assert_eq!(wb.lsp_status_bar_label(), "LSP: 语法高亮可用");
        });

        let _ = std::fs::remove_dir_all(&ws_dir);
        let _ = std::fs::remove_dir_all(&ws2_dir);
    }

    #[gpui_kit::test]
    #[ignore = "requires an installed clangd"]
    fn l03_editor_clangd_without_file_api(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        let dir = unique_test_dir("lsp-editor");
        let project = dir.join("project");
        let build = project.join("build");
        std::fs::create_dir_all(&build).unwrap();
        let source = project.join("main.c");
        std::fs::write(&source, "int main(void) { return 0; }\n").unwrap();
        std::fs::write(
            project.join("CMakeLists.txt"),
            "include($ENV{IDF_PATH}/tools/cmake/project.cmake)\nproject(example)\n",
        )
        .unwrap();
        let commands = serde_json::json!([{
            "directory": project, "file": source,
            "arguments": ["clang", "-DPINARA_PROJECT=1", "-c", "main.c"]
        }]);
        std::fs::write(build.join("compile_commands.json"), commands.to_string()).unwrap();
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            PinaraWorkbench::new_with_config(
                EngineRuntime::new().unwrap(),
                None,
                Some(source.clone()),
                test_config(&dir),
                window,
                cx,
            )
        });
        pump_until(vcx, 1500, |cx| {
            workbench.read_with(cx, |wb, _| {
                wb.lsp_state.status == LspLifecycleStatus::Ready && wb.document_meta().is_some()
            })
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                assert!(wb.lsp_state.bound_compile_commands_dir.is_none());
                wb.editor_adapter().apply_formatted_text(
                    "#ifndef PINARA_PROJECT\n#error missing_flags\n#endif\nint n = unknown_symbol;\n".into(),
                    window, cx);
            });
        });
        pump_until(vcx, 600, |cx| {
            workbench.read_with(cx, |wb, _| wb.clangd_diagnostic_count() >= 2)
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.open_folder(project.clone(), window, cx));
        });
        pump_until(vcx, 600, |cx| {
            workbench.read_with(cx, |wb, _| {
                wb.is_workspace_trust_modal_open()
                    && wb.cmake_preset_catalog().is_some()
                    && !wb.is_cmake_inspecting()
            })
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                assert!(!wb.lsp_state.status.is_active());
                assert!(wb.cmake_file_api_snapshot().is_none());
                assert!(wb.cmake_project.project_config.build.is_esp_idf());
                wb.settings_ui.config.lsp_auto_start = false;
                wb.apply_workspace_trust_choice(WorkspaceTrustState::Trusted, false, window, cx);
                assert!(!wb.lsp_state.status.is_active());
                wb.restart_lsp_server(cx);
            });
        });
        pump_until(vcx, 900, |cx| {
            workbench.read_with(cx, |wb, _| {
                wb.lsp_state.status == LspLifecycleStatus::Ready
                    && wb.clangd_diagnostic_count() == 1
            })
        });
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.lsp_state.bound_compile_commands_dir, Some(build));
            assert_eq!(wb.lsp_state.resynced_documents, 1);
            assert!(wb.document_meta().unwrap().is_dirty());
            assert!(wb.lsp_state.query_drivers.is_empty());
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.apply_workspace_trust_choice(WorkspaceTrustState::Untrusted, false, window, cx);
                assert!(!wb.lsp_state.status.is_active());
                assert_eq!(wb.clangd_diagnostic_count(), 0);
            });
        });
    }

    #[gpui_kit::test]
    fn l03_stm32_fixture_cmake_compile_commands_clangd_binding_plan(cx: &mut TestAppContext) {
        use pinara_core::{describe_header_inference, plan_clangd_binding};

        cx.background_executor.allow_parking();
        let runtime = EngineRuntime::new().expect("engine runtime");
        let ws_dir = unique_test_dir("l03-stm32-plan");
        write_stm32_minimal_fixture(&ws_dir, true);

        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            PinaraWorkbench::new_with_config(
                runtime,
                Some(ws_dir.clone()),
                None,
                WorkbenchConfig {
                    config_dir: Some(unique_test_dir("l03-stm32-cfg")),
                    artifact_cache_dir: Some(unique_test_dir("l03-stm32-art")),
                    auto_probe_tools_on_startup: true,
                    ..WorkbenchConfig::default()
                },
                window,
                cx,
            )
        });

        pump_until(vcx, 1200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.cmake_preset_catalog().is_some()
                    && !wb.is_cmake_inspecting()
                    && wb.tools_probe_report().is_some()
                    && !wb.is_tools_probing()
            })
        });

        // Configure STM32 fixture with real CMake + Ninja + Arm GCC to generate real compile_commands.json
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.trust_and_configure_cmake(window, cx);
            });
        });
        pump_until(vcx, 2500, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.is_cmake_configuring() && wb.cmake_file_api_snapshot().is_some()
            })
        });

        workbench.read_with(vcx, |wb, _| {
            let snap = wb
                .cmake_file_api_snapshot()
                .expect("real STM32 File API snapshot");
            assert!(
                snap.compile_commands.is_ready_for_clangd(),
                "STM32 fixture must generate valid compile_commands.json"
            );
            let arm_gcc = wb.ready_tool_path(ToolKind::ArmGcc);
            assert!(
                arm_gcc.is_some(),
                "Arm GCC should be discovered on this host"
            );

            // Verify real clangd binding plan with an explicit clangd path uses restricted --query-driver
            let fake_clangd_path = Path::new(r"C:\LLVM\bin\clangd.exe");
            let plan = plan_clangd_binding(
                &ws_dir,
                wb.workspace_trust_state(),
                Some(fake_clangd_path),
                arm_gcc.as_deref(),
                Some(snap),
                wb.selected_cmake_preset(),
                wb.selected_cmake_target().map(|t| t.name.as_str()),
            );
            match plan {
                LspBindingPlan::Ready(ready) => {
                    assert_eq!(ready.compile_commands_dir.as_ref(), Some(&snap.build_dir));
                    assert!(ready.compile_commands_entry_count >= 1);
                    assert!(!ready.query_drivers.is_empty());
                    let proc_cfg = ready
                        .config
                        .into_process_config()
                        .expect("valid clangd process config");
                    assert!(
                        proc_cfg.args.iter().any(|a| {
                            a.to_string_lossy().starts_with("--compile-commands-dir=")
                        })
                    );
                    assert!(proc_cfg.args.iter().any(|a| {
                        let s = a.to_string_lossy();
                        s.starts_with("--query-driver=")
                            && s.to_ascii_lowercase().contains("arm-none-eabi-gcc")
                            && !s.contains('*')
                    }));

                    let note = describe_header_inference(
                        &ws_dir.join("Inc").join("board.h"),
                        ready.preset_name.as_deref(),
                        ready.target_name.as_deref(),
                        ready.compile_commands_dir.as_deref(),
                        &ready.conflicting_files,
                    )
                    .expect("header inference note");
                    assert!(note.summary.contains("compile_commands.json"));
                }
                LspBindingPlan::Unavailable(u) => {
                    panic!("expected Ready clangd plan for configured STM32 fixture, got: {u:?}")
                }
            }

            // When real clangd is NOT installed on this host, workbench stays honestly in SyntaxHighlightOnly!
            if wb.ready_tool_path(ToolKind::Clangd).is_none() {
                assert_eq!(wb.lsp_status_bar_label(), "LSP: 语法高亮可用");
            }
        });

        let _ = std::fs::remove_dir_all(&ws_dir);
    }

    #[gpui_kit::test]
    fn serial_monitor_opens_and_refreshes_without_connecting(cx: &mut gpui_kit::TestAppContext) {
        cx.background_executor.allow_parking();
        let root = unique_test_dir("serial-monitor");
        let file = root.join("main.c");
        std::fs::write(&file, "int main(void) {}\n").unwrap();
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            gpui_kit::base::set_reduce_motion_preference(
                gpui_kit::base::ReduceMotionPreference::Reduce,
                cx,
            );
            bind_shortcuts(cx);
            PinaraWorkbench::new_with_config(
                EngineRuntime::new().unwrap(),
                Some(root.clone()),
                Some(file.clone()),
                WorkbenchConfig {
                    config_dir: Some(root.join("config")),
                    artifact_cache_dir: Some(root.join("artifacts")),
                    auto_probe_tools_on_startup: false,
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        pump_until(vcx, 600, |cx| {
            workbench.read_with(cx, |w, _| w.active_tab().is_some())
        });
        crate::app::flash::tests::click(vcx, "btn-toolbar-serial");
        pump_until(vcx, 600, |cx| {
            workbench.read_with(cx, |w, _| {
                w.results_tab == Some(ResultsTab::Serial) && !w.serial_panel.scanning
            })
        });
        crate::app::flash::tests::click(vcx, "btn-serial-refresh");
        pump_until(vcx, 600, |cx| {
            workbench.read_with(cx, |w, _| !w.serial_panel.scanning)
        });
        workbench.read_with(vcx, |w, _| {
            assert_eq!(w.serial_panel.state, serial::SerialState::Disconnected);
            assert!(w.serial_panel.selected.is_none());
            assert_eq!(
                w.serial_panel.status,
                format!("已枚举 {} 个串口", w.serial_panel.ports.len())
            );
        });
    }

    #[gpui_kit::test]
    fn sidebar_compact_folders_and_locate_active_file_render(cx: &mut gpui_kit::TestAppContext) {
        cx.background_executor.allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            ui::init_theme(gpui_kit::component::ThemeMode::Light, cx);
            bind_shortcuts(cx);
        });

        let root = std::env::temp_dir().join(format!(
            "pinara_sidebar_hierarchy_{}_{}",
            std::process::id(),
            current_unix_ms()
        ));
        let nested_src = root.join("apps").join("pinara").join("src");
        std::fs::create_dir_all(&nested_src).unwrap();
        let app_rs = nested_src.join("app.rs");
        let cargo_toml = root.join("apps").join("pinara").join("Cargo.toml");
        std::fs::write(&app_rs, "pub fn hello() {}\n").unwrap();
        std::fs::write(&cargo_toml, "[package]\nname = \"pinara\"\n").unwrap();

        let runtime = EngineRuntime::new().expect("engine runtime");
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                Some(root.clone()),
                Some(app_rs.clone()),
                WorkbenchConfig {
                    auto_probe_tools_on_startup: false,
                    ..test_config(&root)
                },
                window,
                cx,
            )
        });

        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.open_tab_count() == 1
                    && wb.workspace_tree().is_some_and(|ws| {
                        matches!(ws.root.load_state, DirectoryLoadState::Loaded { .. })
                    })
            })
        });

        // Locate active deeply-nested file: lazily expands `apps` -> `pinara` -> `src`,
        // compacts `apps / pinara`, and selects `app.rs` in the sidebar tree.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.locate_active_file_in_tree(window, cx);
            });
        });

        pump_until(vcx, 300, |vcx| {
            workbench.read_with(vcx, |wb, cx| {
                wb.selected_tree_item_label(cx).as_deref() == Some("app.rs")
            })
        });

        workbench.read_with(vcx, |wb, cx| {
            let pinara_key = FilePathKey::from_path(&root.join("apps").join("pinara"));
            let compact_meta = wb
                .tree_row_meta
                .get(pinara_key.as_str())
                .expect("compacted apps/pinara row metadata");
            assert_eq!(compact_meta.segments, vec!["apps", "pinara"]);
            assert_eq!(wb.selected_tree_item_label(cx).as_deref(), Some("app.rs"));
        });

        // Exercise real GPUI layout & paint with guides, compact folder pill, and active branch styling.
        VisualTestContext::update(vcx, |window, cx| {
            window.draw(cx).clear(cx);
        });

        let _ = std::fs::remove_dir_all(&root);
    }

    #[gpui_kit::test]
    fn settings_modal_pages_search_and_persistence(cx: &mut gpui_kit::TestAppContext) {
        cx.background_executor.allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            ui::init_theme(gpui_kit::component::ThemeMode::Light, cx);
            bind_shortcuts(cx);
        });

        let cfg_dir = std::env::temp_dir().join(format!(
            "pinara_settings_modal_{}_{}",
            std::process::id(),
            current_unix_ms()
        ));
        std::fs::create_dir_all(&cfg_dir).unwrap();

        let runtime = EngineRuntime::new().expect("engine runtime");
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                None,
                None,
                WorkbenchConfig {
                    config_dir: Some(cfg_dir.clone()),
                    auto_probe_tools_on_startup: false,
                    ..test_config(&cfg_dir)
                },
                window,
                cx,
            )
        });

        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.settings_ui.config_loaded)
        });

        // Open Settings modal and render every category page without layout/paint panic.
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
            window.click("btn-status-settings", cx);
        });
        workbench.read_with(vcx, |wb, _| assert!(wb.settings_ui.open));

        for page in SettingsPage::ALL {
            VisualTestContext::update(vcx, |window, cx| {
                workbench.update(cx, |wb, cx| {
                    wb.select_settings_page(page, window, cx);
                });
                window.draw(cx).clear(cx);
            });
        }

        // Exercise search results rendering.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.settings_ui.search_query =
                    pinara_core::tr!("settings.general.item_word_wrap_label").to_string();
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });

        // Update settings and verify live application + atomic disk persistence.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.update_app_settings(
                    |s| {
                        s.theme = AppThemePreference::Dark;
                        s.editor_font_size = 16;
                        s.tab_width = 2;
                        s.word_wrap = true;
                        s.compact_folders = false;
                        s.unsaved_files_policy = UnsavedFilesPolicy::SkipSave;
                        s.commit_ai = pinara_core::settings::CommitAiSettings {
                            endpoint: pinara_core::settings::AiEndpoint::Responses,
                            base_url: "http://localhost:11434/v1".into(),
                            model: "local-model".into(),
                        };
                    },
                    window,
                    cx,
                );
            });
        });

        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.settings_ui.saving && wb.settings_ui.store.config_path().exists()
            })
        });

        workbench.read_with(vcx, |wb, cx| {
            assert!(cx.theme().is_dark());
            assert_eq!(cx.theme().mono_font_size, px(16.));
            assert_eq!(wb.build_panel.unsaved_policy, UnsavedFilesPolicy::SkipSave);
        });

        // Reload in a fresh workbench instance and verify persisted settings hydrate automatically.
        let (wb2, vcx2) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                None,
                None,
                WorkbenchConfig {
                    config_dir: Some(cfg_dir.clone()),
                    auto_probe_tools_on_startup: false,
                    ..test_config(&cfg_dir)
                },
                window,
                cx,
            )
        });

        pump_until(vcx2, 200, |vcx| {
            wb2.read_with(vcx, |wb, _| wb.settings_ui.config_loaded)
        });

        wb2.read_with(vcx2, |wb, _| {
            assert_eq!(wb.settings_ui.config.theme, AppThemePreference::Dark);
            assert_eq!(wb.settings_ui.config.editor_font_size, 16);
            assert_eq!(wb.settings_ui.config.tab_width, 2);
            assert!(wb.settings_ui.config.word_wrap);
            assert!(!wb.settings_ui.config.compact_folders);
            let ai = &wb.settings_ui.config.commit_ai;
            assert_eq!(ai.endpoint, pinara_core::settings::AiEndpoint::Responses);
            assert_eq!(ai.base_url, "http://localhost:11434/v1");
            assert_eq!(ai.model, "local-model");
            assert_eq!(
                wb.settings_ui.config.unsaved_files_policy,
                UnsavedFilesPolicy::SkipSave
            );
        });

        let _ = std::fs::remove_dir_all(&cfg_dir);
    }

    #[test]
    fn suggested_save_name_for_untitled_adds_extension_only_when_language_chosen() {
        assert_eq!(
            suggested_save_name_for_untitled("Untitled-1", "plaintext"),
            "Untitled-1"
        );
        assert_eq!(
            suggested_save_name_for_untitled("Untitled-1", "c"),
            "Untitled-1.c"
        );
        assert_eq!(
            suggested_save_name_for_untitled("Untitled-2", "cpp"),
            "Untitled-2.cpp"
        );
        assert_eq!(
            suggested_save_name_for_untitled("Untitled-3", "rust"),
            "Untitled-3.rs"
        );
    }

    fn open_test_workspace<'a>(
        cx: &'a mut TestAppContext,
        runtime: &EngineRuntime,
        ws_dir: &Path,
        cfg_dir: &Path,
        file: &Path,
    ) -> (Entity<PinaraWorkbench>, &'a mut VisualTestContext) {
        cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                Some(ws_dir.to_owned()),
                Some(file.to_owned()),
                WorkbenchConfig {
                    config_dir: Some(cfg_dir.to_owned()),
                    auto_probe_tools_on_startup: false,
                    ..WorkbenchConfig::default()
                },
                window,
                cx,
            )
        })
    }

    fn run_test_git(ws_dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(ws_dir)
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn init_sidebar_repo(ws_dir: &Path) -> PathBuf {
        run_test_git(ws_dir, &["init", "-b", "main"]);
        run_test_git(ws_dir, &["config", "user.email", "test@pinara.dev"]);
        run_test_git(ws_dir, &["config", "user.name", "Pinara Test"]);
        let main_c = ws_dir.join("main.c");
        std::fs::write(&main_c, b"int main(void) { return 0; }\r\n").expect("write main.c");
        main_c
    }

    fn open_test_git_sidebar(workbench: &Entity<PinaraWorkbench>, vcx: &mut VisualTestContext) {
        pump_until(vcx, 1200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.workspace.is_some()
                    && wb.git_panel.snapshot.is_none()
                    && !wb.git_panel.loading
                    && wb.is_workspace_trust_modal_open()
            })
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
            window.click("workspace-trust-modal-trust", cx);
        });
        vcx.run_until_parked();

        // Switch from Files to Git with pending changes.
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
            window.click("btn-sidebar-git", cx);
        });
    }

    fn wait_for_git_sidebar(workbench: &Entity<PinaraWorkbench>, vcx: &mut VisualTestContext) {
        pump_until(vcx, 600, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.sidebar_view == SidebarView::Git && !wb.git_panel.loading
            })
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
        });
    }

    #[gpui_kit::test]
    fn untitled_tab_plus_button_lifecycle_and_save_into_project(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;

        cx.background_executor.allow_parking();
        let runtime = EngineRuntime::new().expect("engine runtime");
        let ws_dir = unique_test_dir("untitled-flow");
        let cfg_dir = unique_test_dir("untitled-cfg");
        let existing_file = ws_dir.join("main.c");
        std::fs::write(&existing_file, b"int main(void) { return 0; }\r\n").expect("seed main.c");

        let (workbench, vcx) = open_test_workspace(cx, &runtime, &ws_dir, &cfg_dir, &existing_file);

        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.tab_strip.len() == 1
                    && wb.workspace.is_some()
                    && wb.is_workspace_trust_modal_open()
            })
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.dismiss_workspace_trust_modal(cx));
            window.render_frame(cx);
        });
        let main_doc_id = workbench.read_with(vcx, |wb, _| wb.tab_strip.active_id().unwrap());

        // Clicking the TitleBar '+' button must create and focus Untitled-1 without creating disk files.
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
            window.click("btn-new-tab", cx);
        });
        let untitled_1 = workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.tab_strip.len(), 2);
            let id = wb.tab_strip.active_id().expect("active Untitled-1");
            let tab = wb.tabs.get(&id).expect("tab 1");
            assert!(tab.meta.is_untitled);
            assert_eq!(tab.meta.display_name(), "Untitled-1");
            assert!(!tab.meta.is_dirty());
            assert!(wb.active_tab_path().is_none());
            id
        });
        assert!(!ws_dir.join("Untitled-1").exists());

        // Clicking '+' again creates Untitled-2; closing clean Untitled-2 closes immediately with no prompt.
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
            window.click("btn-new-tab", cx);
        });
        let untitled_2 = workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.tab_strip.len(), 3);
            let id = wb.tab_strip.active_id().expect("active Untitled-2");
            assert_eq!(wb.tabs[&id].meta.display_name(), "Untitled-2");
            id
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.request_close_tab(untitled_2, window, cx);
            });
        });
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.tab_strip.len(), 2);
            assert!(wb.pending_close.is_none());
            assert!(wb.last_closed_path.is_none());
        });

        // Typing into Untitled-1 marks it dirty without touching the project directory.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.activate_tab(untitled_1, window, cx);
                let editor = wb.tabs[&untitled_1].editor.entity().clone();
                editor.update(cx, |state, cx| {
                    state.insert("int motor_init(void) { return 0; }\n", window, cx);
                });
            });
        });
        workbench.read_with(vcx, |wb, _| {
            assert!(wb.tabs[&untitled_1].meta.is_dirty());
            assert!(!ws_dir.join("Untitled-1").exists());
        });

        // OnTabSwitch auto-save must NOT write an untitled tab to disk.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.settings_ui.config.auto_save = AutoSaveMode::OnTabSwitch;
                wb.activate_tab(main_doc_id, window, cx);
                wb.activate_tab(untitled_1, window, cx);
            });
        });
        workbench.read_with(vcx, |wb, _| {
            assert!(wb.tabs[&untitled_1].meta.is_untitled);
            assert!(wb.tabs[&untitled_1].meta.is_dirty());
            assert!(!ws_dir.join("Untitled-1").exists());
        });

        // Closing dirty Untitled-1 triggers close confirmation instead of discarding edits.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.request_close_tab(untitled_1, window, cx);
            });
        });
        workbench.read_with(vcx, |wb, _| {
            assert!(matches!(
                wb.pending_close,
                Some(PendingCloseAction::Close(ref p)) if p.dirty_names == vec!["Untitled-1"]
            ));
        });
        VisualTestContext::update(vcx, |_, cx| {
            workbench.update(cx, |wb, cx| wb.cancel_pending_close(cx));
        });

        // Disk-only operations decline gracefully on untitled tabs.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.reopen_last_or_reload(window, cx);
                wb.compare_tab_with_disk(untitled_1, window, cx);
            });
        });
        workbench.read_with(vcx, |wb, _| {
            assert!(wb.tabs[&untitled_1].meta.is_untitled);
            assert!(wb.tabs[&untitled_1].disk_snapshot.is_none());
        });

        // Saving Untitled-1 into the project promotes it to a real disk-backed C file.
        let target_file = ws_dir.join("motor.c");
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.save_document_as(
                    untitled_1,
                    SaveAsOptions {
                        target_path: target_file.clone(),
                        encoding: None,
                        line_ending: Some(LineEnding::Lf),
                        close_after_save: false,
                    },
                    window,
                    cx,
                );
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.tabs
                    .get(&untitled_1)
                    .is_some_and(|t| !t.is_saving && !t.meta.is_untitled && !t.meta.is_dirty())
            })
        });

        workbench.read_with(vcx, |wb, _| {
            let tab = wb.tabs.get(&untitled_1).expect("promoted tab");
            assert!(!tab.meta.is_untitled);
            assert!(!tab.meta.is_dirty());
            assert_eq!(tab.editor.language_id(), "c");
            assert_eq!(
                wb.active_tab_path().and_then(|p| p.file_name()),
                Some(std::ffi::OsStr::new("motor.c"))
            );
            let labels = wb.tab_strip.display_labels();
            assert!(
                labels
                    .iter()
                    .any(|(id, label)| *id == untitled_1 && label == "motor.c")
            );
        });
        let saved_on_disk = std::fs::read_to_string(&target_file).expect("read motor.c");
        assert_eq!(saved_on_disk, "int motor_init(void) { return 0; }\n");

        // Subsequent edits and regular Save now write directly to motor.c without re-prompting.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let editor = wb.tabs[&untitled_1].editor.entity().clone();
                editor.update(cx, |state, cx| {
                    state.insert("// ok\n", window, cx);
                });
            });
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.save_document(untitled_1, false, window, cx);
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.tabs
                    .get(&untitled_1)
                    .is_some_and(|t| !t.is_saving && !t.meta.is_dirty())
            })
        });
        let updated_on_disk = std::fs::read_to_string(&target_file).expect("read updated motor.c");
        assert!(updated_on_disk.contains("// ok"));

        let _ = std::fs::remove_dir_all(&ws_dir);
        let _ = std::fs::remove_dir_all(&cfg_dir);
    }

    #[gpui_kit::test]
    fn git_log_sidebars_animate_independently_and_keep_toggles_pinned(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        let runtime = EngineRuntime::new().unwrap();
        let ws = unique_test_dir("git-log-sidebars");
        let cfg = unique_test_dir("git-log-sidebars-cfg");
        let file = init_sidebar_repo(&ws);
        run_test_git(&ws, &["add", "main.c"]);
        run_test_git(&ws, &["commit", "-m", "initial"]);
        let (wb, vcx) = open_test_workspace(cx, &runtime, &ws, &cfg, &file);
        open_test_git_sidebar(&wb, vcx);
        wait_for_git_sidebar(&wb, vcx);

        let left = "git-log-branches-slot";
        let right = "git-log-details-slot";
        let (branches, details, left_btn, right_btn) = vcx.update(|window, cx| {
            cx.set_reduce_motion(true);
            wb.update(cx, |wb, cx| wb.open_results_tab(ResultsTab::GitHistory, cx));
            window.render_frame(cx);
            let start = (
                window.find(left).bounds(),
                window.find(right).bounds(),
                window.find("git-log-toggle-branches-l").bounds(),
                window.find("git-log-toggle-details-r").bounds(),
            );
            cx.set_reduce_motion(false);
            window.click("git-log-toggle-branches-l", cx);
            window.render_frame(cx);
            window.click("git-log-toggle-details-r", cx);
            window.render_frame(cx);
            start
        });
        vcx.executor().advance_clock(Duration::from_millis(64));
        vcx.update(|window, cx| {
            window.render_frame(cx);
            let l = window.find(left).bounds();
            let r = window.find(right).bounds();
            assert_eq!(l.left(), branches.left());
            assert_eq!(r.right(), details.right());
            assert!(l.size.width > px(0.) && l.size.width < branches.size.width);
            assert!(r.size.width > px(0.) && r.size.width < details.size.width);
            assert_eq!(window.find("git-log-toggle-branches-c").bounds(), left_btn);
            assert_eq!(window.find("git-log-toggle-details-c").bounds(), right_btn);
            window.click("git-log-toggle-branches-c", cx);
            window.render_frame(cx);
            assert_eq!(window.find(left).bounds(), l);
        });
        vcx.executor().advance_clock(Duration::from_secs(1));
        vcx.update(|window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find(left).bounds(), branches);
            assert!(window.try_find(right).is_none());
            assert_eq!(window.find("git-log-toggle-details-c").bounds(), right_btn);
            cx.set_reduce_motion(true);
            window.click("git-log-toggle-details-c", cx);
            window.render_frame(cx);
            assert_eq!(window.find(right).bounds(), details);
            window.click("git-log-toggle-branches-l", cx);
            window.render_frame(cx);
            assert!(window.try_find(left).is_none());
            assert_eq!(window.find("git-log-toggle-branches-c").bounds(), left_btn);

            // In the editor the details toggle shares its edge with the close button.
            window.click("git-log-placement-toggle", cx);
            window.render_frame(cx);
            let toggle = window.find("git-log-toggle-details-r").bounds();
            let close = window.find("git-log-close-editor-b").bounds();
            window.click("git-log-toggle-details-r", cx);
            window.render_frame(cx);
            assert!(window.try_find(right).is_none());
            assert_eq!(window.find("git-log-toggle-details-c").bounds(), toggle);
            assert_eq!(window.find("git-log-close-editor-a").bounds(), close);
        });
        let _ = std::fs::remove_dir_all(&ws);
        let _ = std::fs::remove_dir_all(&cfg);
    }

    #[gpui_kit::test]
    fn sidebar_git_workflows_keep_history_and_mutations_consistent(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        cx.background_executor.allow_parking();
        let runtime = EngineRuntime::new().expect("engine runtime");
        let ws_dir = unique_test_dir("git-sidebar-ws");
        let cfg_dir = unique_test_dir("git-sidebar-cfg");

        // Initialize a real git repository with commits + staged + unstaged + untracked changes.
        let main_c = init_sidebar_repo(&ws_dir);
        let run_git = |args: &[&str]| run_test_git(&ws_dir, args);
        std::fs::write(ws_dir.join("old.c"), "renamed\n").unwrap();
        std::fs::write(ws_dir.join("deleted.c"), "deleted\n").unwrap();
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "initial commit"]);
        let parent_oid = run_git(&["rev-parse", "HEAD"]);
        std::fs::rename(ws_dir.join("old.c"), ws_dir.join("renamed.c")).unwrap();
        std::fs::remove_file(ws_dir.join("deleted.c")).unwrap();
        std::fs::write(ws_dir.join("added.c"), "added\n").unwrap();
        std::fs::write(&main_c, "int main(void) { return 2; }\n").unwrap();
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "second commit"]);
        let commit_oid = run_git(&["rev-parse", "HEAD"]);
        std::fs::remove_file(ws_dir.join("renamed.c")).unwrap();
        std::fs::write(ws_dir.join("added.c"), "local edits\n").unwrap();
        // Create staged + unstaged + untracked changes
        std::fs::write(ws_dir.join("staged.c"), b"int staged = 1;\n").expect("write staged.c");
        run_git(&["add", "staged.c"]);
        std::fs::write(&main_c, b"int main(void) { return 1; }\r\n").expect("modify main.c");
        std::fs::write(ws_dir.join("untracked.c"), b"int u = 2;\n").expect("write untracked.c");

        let (workbench, vcx) = open_test_workspace(cx, &runtime, &ws_dir, &cfg_dir, &main_c);
        open_test_git_sidebar(&workbench, vcx);
        for _ in 0..10 {
            vcx.executor().advance_clock(Duration::from_millis(16));
            VisualTestContext::update(vcx, |window, cx| {
                window.render_frame(cx);
            });
        }
        pump_until(vcx, 400, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.sidebar_view == SidebarView::Git && !wb.git_panel.loading
            })
        });
        workbench.update(vcx, |wb, cx| {
            wb.settings_ui.config.git_log_in_editor = true;
            wb.open_results_tab(ResultsTab::Output, cx);
        });
        for _ in 0..10 {
            vcx.executor().advance_clock(Duration::from_millis(16));
            VisualTestContext::update(vcx, |window, cx| {
                window.render_frame(cx);
            });
        }
        // Without a provider the compose action opens Git settings and preserves the draft.
        VisualTestContext::update(vcx, |window, cx| {
            window.click("git-ai-generate", cx);
            window.render_frame(cx);
            workbench.update(cx, |wb, cx| {
                assert!(wb.settings_ui.open);
                assert_eq!(wb.settings_ui.active_page, SettingsPage::Git);
                assert!(wb.git_panel.commit_input.read(cx).value().is_empty());
                wb.close_settings_modal(window, cx);
            });
            window.render_frame(cx);
        });
        // Exercise Git Log open (independent full-width bottom dock -> editor placement -> back),
        // verify dual-bottom-panel geometry (sidebar + center/terminal split above full-width Git dock),
        // staging/flat toggles, modal open/close, and history drawer collapse/expand inside Git view.
        VisualTestContext::update(vcx, |window, cx| {
            // An explicit bottom tab click takes precedence over the sidebar preference.
            window.click("tab-results-history", cx);
            window.render_frame(cx);
            workbench.read_with(cx, |wb, _| {
                assert_eq!(wb.results_tab, Some(ResultsTab::GitHistory));
                assert!(!wb.git_panel.log.open_in_editor);
                assert!(wb.settings_ui.config.git_log_in_editor);
            });
        });
        pump_until(vcx, 400, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.is_git_log_open()
                    && !wb.git_panel.log.loading
                    && !wb.git_panel.log.commits.is_empty()
            })
        });
        for _ in 0..25 {
            vcx.executor().advance_clock(Duration::from_millis(16));
            VisualTestContext::update(vcx, |window, cx| {
                window.render_frame(cx);
            });
        }
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
            workbench.read_with(cx, |wb, _| {
                assert_eq!(wb.results_tab, Some(ResultsTab::GitHistory));
                assert!(wb.terminal_panel_visible);
            });
            // Toggling the terminal panel must not close the Git Log bottom dock.
            workbench.update(cx, |wb, cx| {
                wb.on_toggle_bottom_panel(&ToggleBottomPanel, window, cx);
            });
            workbench.read_with(cx, |wb, _| {
                assert!(!wb.terminal_panel_visible);
                assert_eq!(wb.results_tab, Some(ResultsTab::GitHistory));
            });
            workbench.update(cx, |wb, cx| {
                wb.on_toggle_bottom_panel(&ToggleBottomPanel, window, cx);
            });
            window.render_frame(cx);

            // Toggle Git Log to editor area and render full 3-pane log there.
            window.click("git-log-placement-toggle", cx);
            window.render_frame(cx);
            workbench.read_with(cx, |wb, _| {
                assert!(wb.git_panel.log.open_in_editor);
                assert!(wb.results_tab.is_none());
                assert!(wb.terminal_panel_visible);
            });
            // Toggle back to docked bottom panel.
            window.click("git-log-placement-toggle", cx);
            window.render_frame(cx);
            workbench.read_with(cx, |wb, _| {
                assert!(!wb.git_panel.log.open_in_editor);
                assert_eq!(wb.results_tab, Some(ResultsTab::GitHistory));
                assert!(wb.terminal_panel_visible);
            });
        });
        for _ in 0..25 {
            vcx.executor().advance_clock(Duration::from_millis(16));
            VisualTestContext::update(vcx, |window, cx| {
                window.render_frame(cx);
            });
        }
        VisualTestContext::update(vcx, |window, cx| {
            // Collapsing the Git bottom dock must keep the terminal panel open.
            window.click("results-panel-collapse", cx);
            window.render_frame(cx);
            workbench.read_with(cx, |wb, _| {
                assert!(wb.results_tab.is_none());
                assert!(wb.terminal_panel_visible);
            });
            // Reopen from the status bar after viewing history. The default is always Output.
            window.click("status-results-toggle", cx);
            workbench.read_with(cx, |wb, _| {
                assert_eq!(wb.results_tab, Some(ResultsTab::Output))
            });
            window.render_frame(cx);
            window.click("status-results-toggle", cx);
            workbench.read_with(cx, |wb, _| assert!(wb.results_tab.is_none()));
            // Re-open Git bottom dock before continuing sidebar checks.
            window.click("git-header-log", cx);
            window.render_frame(cx);
            // Exercise Staging Area layout and New Branch modal.
            workbench.update(cx, |wb, cx| {
                wb.settings_ui.config.git_staging_area = true;
                wb.git_open_modal(
                    crate::panels::git::GitModalDialog::NewBranch { base: None },
                    window,
                    cx,
                );
            });
            window.render_frame(cx);
            window.click("git-modal-cancel", cx);
            workbench.update(cx, |wb, cx| {
                wb.settings_ui.config.git_staging_area = false;
                cx.notify();
            });
            window.render_frame(cx);
        });
        // Review the staged addition after a later worktree edit.
        std::fs::write(ws_dir.join("staged.c"), "working copy\n").unwrap();
        for (staged, expected_left, expected_right) in [
            (true, "", "int staged = 1;\n"),
            (false, "int staged = 1;\n", "working copy\n"),
        ] {
            VisualTestContext::update(vcx, |window, cx| {
                workbench.update(cx, |wb, cx| {
                    wb.open_git_file_diff(
                        "staged.c".into(),
                        Some(if staged {
                            pinara_core::GitCommitGroup::Staged
                        } else {
                            pinara_core::GitCommitGroup::Changes
                        }),
                        window,
                        cx,
                    )
                });
            });
            pump_until(vcx, 400, |vcx| {
                workbench.read_with(vcx, |wb, _| wb.git_panel.comparison.is_some())
            });
            workbench.update(vcx, |wb, cx| {
                let comparison = wb.git_panel.comparison.take().unwrap();
                assert_eq!(comparison.left.snapshot_text(cx), expected_left);
                assert_eq!(comparison.right.snapshot_text(cx), expected_right);
            });
        }

        // History compares immutable blobs even when local files or editor tabs are absent.
        for (path, original, left, right) in [
            ("renamed.c", Some("old.c"), "renamed\n", "renamed\n"),
            ("deleted.c", None, "deleted\n", ""),
            ("added.c", None, "", "added\n"),
            (
                "main.c",
                None,
                "int main(void) { return 0; }\n",
                "int main(void) { return 2; }\n",
            ),
        ] {
            VisualTestContext::update(vcx, |window, cx| {
                workbench.update(cx, |wb, cx| {
                    wb.open_git_commit_file_diff(
                        commit_oid.clone(),
                        Some(parent_oid.clone()),
                        path.into(),
                        original.map(str::to_string),
                        window,
                        cx,
                    );
                });
            });
            pump_until(vcx, 400, |vcx| {
                workbench.read_with(vcx, |wb, _| wb.git_panel.comparison.is_some())
            });
            VisualTestContext::update(vcx, |window, cx| {
                window.render_frame(cx);
                workbench.read_with(cx, |wb, cx| {
                    let diff = wb.git_panel.comparison.as_ref().unwrap();
                    assert_eq!(diff.left.snapshot_text(cx), left);
                    assert_eq!(diff.right.snapshot_text(cx), right);
                    assert_eq!(
                        diff.revisions.as_ref(),
                        Some(&(parent_oid[..7].to_string(), commit_oid[..7].to_string(),))
                    );
                });
                window.click("git-comparison-close", cx);
            });
        }
        // A later request for the same path supersedes the previous commit.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.open_git_commit_file_diff(
                    commit_oid.clone(),
                    Some(parent_oid.clone()),
                    "main.c".into(),
                    None,
                    window,
                    cx,
                );
                let cancelled = wb.git_panel.comparison_cancel.clone().unwrap();
                wb.open_git_commit_file_diff(
                    parent_oid.clone(),
                    None,
                    "main.c".into(),
                    None,
                    window,
                    cx,
                );
                assert!(cancelled.is_cancelled());
            });
        });
        pump_until(vcx, 400, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.git_panel.comparison.is_some())
        });
        workbench.update(vcx, |wb, cx| {
            let diff = wb.git_panel.comparison.take().unwrap();
            assert_eq!(diff.left.snapshot_text(cx), "");
            assert_eq!(
                diff.right.snapshot_text(cx),
                "int main(void) { return 0; }\n"
            );
        });
        // A failed revision read cannot leave the previous comparison visible.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.open_git_commit_file_diff(
                    "invalid-revision".into(),
                    None,
                    "main.c".into(),
                    None,
                    window,
                    cx,
                );
            });
        });
        pump_until(vcx, 400, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.git_panel.comparison_cancel.is_none())
        });
        workbench.read_with(vcx, |wb, _| {
            assert!(wb.git_panel.comparison.is_none());
            assert!(!wb.status_notice.is_empty());
        });
        // HEAD comparison keeps the existing editable worktree buffer.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.open_git_file_diff("main.c".into(), None, window, cx)
            });
        });
        pump_until(vcx, 400, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.git_panel.comparison_cancel.is_none())
        });
        workbench.read_with(vcx, |wb, cx| {
            let tab = &wb.tabs[&wb.tab_strip.find_by_path(&main_c).unwrap()];
            assert_eq!(
                tab.disk_snapshot.as_ref().unwrap().snapshot_text(cx),
                "int main(void) { return 2; }\n"
            );
            assert_eq!(
                tab.editor.snapshot_text(cx),
                "int main(void) { return 1; }\n"
            );
        });

        // Repeated refreshes during a mutation preserve the operation and its completion.
        let log_epoch = workbench.read_with(vcx, |wb, _| wb.git_panel.log.log_epoch);
        let (release, hold) = tokio::sync::oneshot::channel();
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.run_git_mutation(
                    "busy".into(),
                    "done".into(),
                    window,
                    cx,
                    |cancel| async move {
                        hold.await.unwrap();
                        assert!(!cancel.is_cancelled());
                        Ok(String::new())
                    },
                );
                let epoch = wb.git_panel.epoch;
                wb.run_git_mutation_logged(
                    "duplicate",
                    "busy".into(),
                    "unexpected".into(),
                    window,
                    cx,
                    |_| async { panic!("duplicate operation must not run") },
                );
                wb.git_panel.commit_input.update(cx, |input, cx| {
                    input.set_value("keep draft", window, cx);
                });
                wb.git_commit_from_sidebar(false, false, window, cx);
                assert_eq!(
                    wb.git_panel.commit_input.read(cx).value().as_ref(),
                    "keep draft"
                );
                wb.refresh_git_status(window, cx);
                wb.refresh_git_status(window, cx);
                assert_eq!(wb.git_panel.epoch, epoch);
                assert!(wb.git_panel.busy_label.is_some());
            });
        });
        release.send(()).unwrap();
        pump_until(vcx, 400, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.git_panel.busy_label.is_none() && !wb.git_panel.loading
            })
        });
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.status_notice, "done");
            assert!(wb.git_panel.log.log_epoch > log_epoch);
        });
        // Undo uses the same lifecycle and restores the full message to the compose input.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.git_open_modal(
                    crate::panels::git::GitModalDialog::ConfirmUndoCommit {
                        subject: "second commit".into(),
                    },
                    window,
                    cx,
                );
                wb.git_submit_modal_dialog(window, cx);
            });
        });
        pump_until(vcx, 400, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.git_panel.busy_label.is_none() && !wb.git_panel.loading
            })
        });
        workbench.read_with(vcx, |wb, cx| {
            assert_eq!(
                wb.git_panel.commit_input.read(cx).value().as_ref(),
                "second commit"
            );
            assert_eq!(wb.git_panel.snapshot.as_ref().unwrap().head_oid, parent_oid);
        });
        // Switching to a folder without its own repository exposes the initialization action.
        let folder = ws_dir.join("firmware");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("driver.c"), b"int driver;\n").unwrap();
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.git_toggle_amend(window, cx);
                wb.git_request_discard_all(window, cx);
                assert!(wb.git_panel.amend && wb.git_panel.modal.is_some());
                wb.open_git_commit_file_diff(
                    commit_oid.clone(),
                    Some(parent_oid.clone()),
                    "main.c".into(),
                    None,
                    window,
                    cx,
                );
                let cancelled = wb.git_panel.comparison_cancel.clone().unwrap();
                wb.open_folder(folder.clone(), window, cx);
                assert!(cancelled.is_cancelled());
                assert!(wb.git_panel.comparison.is_none());
                assert!(!wb.git_panel.amend && wb.git_panel.modal.is_none());
                assert!(wb.git_panel.commit_input.read(cx).value().is_empty());
            });
        });
        pump_until(vcx, 600, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.is_workspace_trust_modal_open() && !wb.git_panel.loading
            })
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
            window.click("workspace-trust-modal-trust", cx);
        });
        pump_until(vcx, 600, |vcx| {
            workbench.read_with(vcx, |wb, _| !wb.git_panel.loading)
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
            window.click("git-init-repo-btn", cx);
        });
        pump_until(vcx, 600, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.git_panel
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.repo_root == folder)
            })
        });
        workbench.read_with(vcx, |wb, _| {
            let entries = &wb.git_panel.snapshot.as_ref().unwrap().entries;
            assert!(entries.iter().any(|entry| entry.rel_path == "driver.c"));
            assert!(!entries.iter().any(|entry| entry.rel_path == "staged.c"));
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
            workbench.update(cx, |wb, cx| {
                wb.settings_ui.config.git_enabled = false;
                cx.notify();
            });
            window.render_frame(cx);
            workbench.update(cx, |wb, cx| {
                wb.settings_ui.config.git_enabled = true;
                cx.notify();
            });
            window.render_frame(cx);
            window.click("show-files", cx);
            window.render_frame(cx);
        });
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.sidebar_view, SidebarView::Files);
        });

        let _ = std::fs::remove_dir_all(&ws_dir);
        let _ = std::fs::remove_dir_all(&cfg_dir);
    }

    #[gpui_kit::test]
    fn sidebar_git_hover_actions_prepaint_before_paint(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        cx.background_executor.allow_parking();
        let runtime = EngineRuntime::new().expect("engine runtime");
        let ws_dir = unique_test_dir("git-hover-ws");
        let cfg_dir = unique_test_dir("git-hover-cfg");

        let main_c = init_sidebar_repo(&ws_dir);
        run_test_git(&ws_dir, &["add", "main.c"]);
        run_test_git(&ws_dir, &["commit", "-m", "initial commit"]);
        // Create a stash so the stash drawer is also rendered.
        std::fs::write(&main_c, b"int main(void) { return 42; }\r\n").expect("modify for stash");
        run_test_git(&ws_dir, &["stash", "push", "-m", "wip stash"]);
        // Leave working tree dirty so change group & file rows render.
        std::fs::write(&main_c, b"int main(void) { return 1; }\r\n").expect("modify main.c");

        let (workbench, vcx) = open_test_workspace(cx, &runtime, &ws_dir, &cfg_dir, &main_c);
        open_test_git_sidebar(&workbench, vcx);
        wait_for_git_sidebar(&workbench, vcx);

        // Hover every group_hover row/header in the Git sidebar (previously panicked with
        // `must call prepaint before paint` when `.hidden().group_hover(..., |s| s.flex())`
        // skipped prepainting child Buttons and then tried to paint them on hover).
        for id in [
            "git-drawer-stash-clear",
            "git-file-open-1",
            "git-grp-rev-Changes",
        ] {
            let center =
                VisualTestContext::update(vcx, |window, _cx| window.find(id).bounds().center());
            vcx.simulate_mouse_move(center, None, gpui_kit::Modifiers::none());
            VisualTestContext::update(vcx, |window, cx| {
                window.render_frame(cx);
            });
        }

        // Hovering and clicking the stash header itself (left of the clear-all button)
        // must toggle `stashes_expanded` cleanly without panicking.
        let before = workbench.read_with(vcx, |wb, _| wb.git_panel.stashes_expanded);
        let clear_bounds = VisualTestContext::update(vcx, |window, _cx| {
            window.find("git-drawer-stash-clear").bounds()
        });
        let hdr_click_pos = clear_bounds.center() - gpui_kit::point(px(100.), px(0.));
        vcx.simulate_mouse_move(hdr_click_pos, None, gpui_kit::Modifiers::none());
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
        });
        vcx.simulate_click(hdr_click_pos, gpui_kit::Modifiers::none());
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
        });
        let after = workbench.read_with(vcx, |wb, _| wb.git_panel.stashes_expanded);
        assert_ne!(
            before, after,
            "clicking git-drawer-stash-hdr while hovered must toggle stashes_expanded"
        );

        let _ = std::fs::remove_dir_all(&ws_dir);
        let _ = std::fs::remove_dir_all(&cfg_dir);
    }

    #[gpui_kit::test]
    fn sidebar_git_delete_all_untracked_requires_confirmation(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        cx.background_executor.allow_parking();
        let runtime = EngineRuntime::new().expect("engine runtime");
        let ws_dir = unique_test_dir("git-del-untracked-ws");
        let cfg_dir = unique_test_dir("git-del-untracked-cfg");

        let main_c = init_sidebar_repo(&ws_dir);
        run_test_git(&ws_dir, &["add", "main.c"]);
        run_test_git(&ws_dir, &["commit", "-m", "initial commit"]);
        // Tracked modification + multiple untracked files.
        std::fs::write(&main_c, b"int main(void) { return 7; }\r\n").expect("modify main.c");
        let untracked_a = ws_dir.join("arm-none-eabi.cmake");
        let untracked_b = ws_dir.join("notes.tmp");
        std::fs::write(&untracked_a, b"set(CMAKE_SYSTEM_NAME Generic)\n").expect("write a");
        std::fs::write(&untracked_b, b"draft\n").expect("write b");

        let (workbench, vcx) = open_test_workspace(cx, &runtime, &ws_dir, &cfg_dir, &main_c);
        open_test_git_sidebar(&workbench, vcx);
        wait_for_git_sidebar(&workbench, vcx);

        // The Untracked group's delete-all button sits inline on the group header row (right of
        // the checkbox, leaving room for the count pill on the far right) and opens a confirmation
        // modal directly on click without collapsing the group or deleting files immediately.
        let (chk_bounds, btn_bounds) = VisualTestContext::update(vcx, |window, _cx| {
            (
                window.find("git-grp-chk-Untracked").bounds(),
                window.find("git-grp-rev-Untracked").bounds(),
            )
        });
        assert!(
            btn_bounds.left() > chk_bounds.right(),
            "delete-all button ({btn_bounds:?}) must sit to the right of group checkbox ({chk_bounds:?})"
        );
        let btn_center = btn_bounds.center();
        vcx.simulate_click(btn_center, gpui_kit::Modifiers::none());
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
        });
        workbench.read_with(vcx, |wb, _| {
            assert!(
                !wb.git_panel
                    .collapsed_groups
                    .contains(&pinara_core::GitCommitGroup::Untracked),
                "clicking delete-all button must not collapse the Untracked group"
            );
        });

        workbench.read_with(vcx, |wb, _| match wb.git_panel.modal.as_ref() {
            Some(crate::panels::git::GitModalDialog::ConfirmDiscardPaths { items, .. }) => {
                assert_eq!(items.len(), 2);
                assert!(items.iter().all(|(_, untracked)| *untracked));
            }
            other => panic!("expected ConfirmDiscardPaths modal, got {other:?}"),
        });
        assert!(untracked_a.exists());
        assert!(untracked_b.exists());

        // Cancelling the confirmation keeps all untracked files untouched.
        VisualTestContext::update(vcx, |window, cx| {
            window.click("git-modal-cancel", cx);
            window.render_frame(cx);
        });
        workbench.read_with(vcx, |wb, _| assert!(wb.git_panel.modal.is_none()));
        assert!(untracked_a.exists());
        assert!(untracked_b.exists());

        // Re-open via delete-all action and confirm -> only untracked files are deleted.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.git_request_delete_all_untracked(window, cx);
            });
            window.render_frame(cx);
            window.click("git-modal-submit", cx);
            window.render_frame(cx);
        });
        pump_until(vcx, 1200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.git_panel.busy_label.is_none()
                    && !wb.git_panel.loading
                    && wb
                        .git_panel
                        .snapshot
                        .as_ref()
                        .is_some_and(|snap| snap.entries.iter().all(|e| !e.is_untracked()))
            })
        });

        assert!(
            !untracked_a.exists(),
            "arm-none-eabi.cmake should be deleted"
        );
        assert!(!untracked_b.exists(), "notes.tmp should be deleted");
        assert!(main_c.exists(), "tracked main.c must remain intact");
        assert_eq!(
            std::fs::read_to_string(&main_c).unwrap(),
            "int main(void) { return 7; }\r\n"
        );

        let _ = std::fs::remove_dir_all(&ws_dir);
        let _ = std::fs::remove_dir_all(&cfg_dir);
    }

    #[cfg(windows)]
    #[gpui_kit::test]
    async fn quick_install_ui_runs_shared_llvm_install_and_supports_cancellation(
        cx: &mut TestAppContext,
    ) {
        use gpui_kit::test::TestWindowExt as _;
        use pinara_core::{FormatterTool, PackageManagerKind};
        use pinara_engine::install::{PackageManagerInventory, ResolvedPackageManager};
        use pinara_engine::tools::ToolDiscoveryOptions;
        use std::collections::BTreeMap;

        cx.background_executor.allow_parking();
        let runtime = EngineRuntime::new().expect("engine runtime");
        let shim_dir = unique_test_dir("qi-shims");
        let cfg_dir = unique_test_dir("qi-cfg");

        let winget_shim = shim_dir.join("winget.cmd");
        std::fs::write(
            &winget_shim,
            "@echo off\r\necho Found LLVM [LLVM.LLVM]\r\necho Successfully installed\r\nexit /b 0\r\n",
        )
        .expect("write winget shim");
        let pip_shim = shim_dir.join("pip.cmd");
        std::fs::write(
            &pip_shim,
            "@echo off\r\necho Installing cmakelang...\r\nping -n 30 127.0.0.1 >nul\r\n",
        )
        .expect("write pip shim");

        let mut managers = BTreeMap::new();
        managers.insert(
            PackageManagerKind::Winget,
            ResolvedPackageManager {
                manager: PackageManagerKind::Winget,
                executable: winget_shim,
                prefix_args: Vec::new(),
            },
        );
        managers.insert(
            PackageManagerKind::Pip,
            ResolvedPackageManager {
                manager: PackageManagerKind::Pip,
                executable: pip_shim,
                prefix_args: Vec::new(),
            },
        );
        let mock_inventory = PackageManagerInventory { managers };

        let empty_discovery = ToolDiscoveryOptions {
            working_dir: shim_dir.clone(),
            search_path_env: Some(std::ffi::OsString::new()),
            extra_search_dirs: Vec::new(),
            include_system_common_dirs: false,
            include_cmd_shims: true,
            timeout: Duration::from_secs(5),
            probe_epoch: 0,
        };

        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            let mut wb = PinaraWorkbench::new_with_config(
                runtime.clone(),
                None,
                None,
                WorkbenchConfig {
                    config_dir: Some(cfg_dir.clone()),
                    tool_discovery_override: Some(empty_discovery.clone()),
                    auto_probe_tools_on_startup: false,
                    ..WorkbenchConfig::default()
                },
                window,
                cx,
            );
            wb.quick_install.test_inventory_override = Some(mock_inventory.clone());
            wb
        });

        // Open Settings -> Toolchain and wait for probe + mock package manager inventory.
        workbench.update_in(vcx, |wb, window, cx| {
            wb.open_settings_modal(Some(SettingsPage::Toolchain), window, cx);
        });
        pump_until(vcx, 600, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.tools_settings.report.is_some()
                    && !wb.tools_settings.probing_all
                    && wb.quick_install.inventory_loaded
            })
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
        });

        // Switch through LanguageServices and Format pages to verify rendering & async formatter probe.
        workbench.update_in(vcx, |wb, window, cx| {
            wb.select_settings_page(SettingsPage::LanguageServices, window, cx);
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
        });
        workbench.update_in(vcx, |wb, window, cx| {
            wb.select_settings_page(SettingsPage::Format, window, cx);
        });
        pump_until(vcx, 600, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.quick_install.formatter_probes_loaded)
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
        });

        // Trigger quick install for clangd (LLVM.LLVM) and verify it succeeds and also reflects on clang-format.
        let clangd_target = InstallTarget::Tool(ToolKind::Clangd);
        let clang_fmt_target = InstallTarget::Formatter(FormatterTool::ClangFormat);
        workbench.update_in(vcx, |wb, window, cx| {
            wb.start_quick_install(clangd_target, None, window, cx);
        });
        pump_until(vcx, 600, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                matches!(
                    wb.quick_install
                        .job_for_target(clangd_target)
                        .map(|j| &j.status),
                    Some(InstallJobUiStatus::Succeeded { .. })
                )
            })
        });
        workbench.read_with(vcx, |wb, _| {
            let shared = wb
                .quick_install
                .job_for_target(clang_fmt_target)
                .expect("LLVM.LLVM install should also map to clang-format");
            assert!(matches!(
                shared.status,
                InstallJobUiStatus::Succeeded { .. }
            ));
        });

        // Trigger slow cmake-format install and cancel cleanly.
        let cmake_fmt_target = InstallTarget::Formatter(FormatterTool::CmakeFormat);
        workbench.update_in(vcx, |wb, window, cx| {
            wb.start_quick_install(cmake_fmt_target, None, window, cx);
        });
        workbench.read_with(vcx, |wb, _| {
            assert!(wb.quick_install.is_installing(cmake_fmt_target));
        });
        workbench.update_in(vcx, |wb, _window, cx| {
            wb.cancel_quick_install(cmake_fmt_target, cx);
        });
        pump_until(vcx, 600, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                matches!(
                    wb.quick_install
                        .job_for_target(cmake_fmt_target)
                        .map(|j| &j.status),
                    Some(InstallJobUiStatus::Cancelled)
                )
            })
        });

        let _ = std::fs::remove_dir_all(&shim_dir);
        let _ = std::fs::remove_dir_all(&cfg_dir);
    }

    #[gpui_kit::test]
    fn workspace_trust_first_open_modal_persistence_and_auto_trust_setting(
        cx: &mut TestAppContext,
    ) {
        use gpui_kit::test::TestWindowExt as _;

        cx.background_executor.allow_parking();
        let runtime = EngineRuntime::new().expect("engine runtime");
        let ws_a = unique_test_dir("trust-ws-a");
        let ws_b = unique_test_dir("trust-ws-b");
        let ws_c = unique_test_dir("trust-ws-c");
        let cfg_dir = unique_test_dir("trust-cfg");
        std::fs::write(ws_a.join("main.c"), b"int main(void) { return 0; }\n").unwrap();
        std::fs::write(ws_b.join("main.c"), b"int main(void) { return 1; }\n").unwrap();
        std::fs::write(ws_c.join("main.c"), b"int main(void) { return 2; }\n").unwrap();

        // 1) First-time open of ws_a must stay Untrusted and automatically show the trust modal.
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                Some(ws_a.clone()),
                None,
                WorkbenchConfig {
                    config_dir: Some(cfg_dir.clone()),
                    auto_probe_tools_on_startup: false,
                    ..WorkbenchConfig::default()
                },
                window,
                cx,
            )
        });
        pump_until(vcx, 600, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.settings_ui.config_loaded && wb.is_workspace_trust_modal_open()
            })
        });
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.workspace_trust_state(), WorkspaceTrustState::Untrusted);
            assert!(wb.is_workspace_trust_modal_open());
        });

        // 2) Choose Restricted mode -> closes modal, persists Untrusted, does NOT re-prompt on reopen.
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("workspace-trust-modal-restrict").is_some());
            assert!(window.try_find("workspace-trust-modal-trust").is_some());
            window.click("workspace-trust-modal-restrict", cx);
        });
        pump_until(vcx, 400, |vcx| {
            workbench.read_with(vcx, |wb, _| !wb.settings_ui.saving)
        });
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.workspace_trust_state(), WorkspaceTrustState::Untrusted);
            assert!(!wb.is_workspace_trust_modal_open());
            assert_eq!(
                wb.settings_ui.config.workspace_trust_decision(&ws_a),
                Some(WorkspaceTrustState::Untrusted)
            );
        });

        // Reopen ws_a in a brand-new workbench instance with the same config_dir.
        let (wb2, vcx2) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                Some(ws_a.clone()),
                None,
                WorkbenchConfig {
                    config_dir: Some(cfg_dir.clone()),
                    auto_probe_tools_on_startup: false,
                    ..WorkbenchConfig::default()
                },
                window,
                cx,
            )
        });
        pump_until(vcx2, 600, |vcx| {
            wb2.read_with(vcx, |wb, _| {
                wb.settings_ui.config_loaded && wb.workspace_trust_evaluated_epoch.is_some()
            })
        });
        wb2.read_with(vcx2, |wb, _| {
            assert_eq!(wb.workspace_trust_state(), WorkspaceTrustState::Untrusted);
            assert!(
                !wb.is_workspace_trust_modal_open(),
                "remembered restricted workspace must not prompt again"
            );
        });

        // 3) Click status bar trust button -> switch ws_a to Trusted -> reopen remembers Trusted.
        VisualTestContext::update(vcx2, |window, cx| {
            window.render_frame(cx);
            window.click("status-workspace-trust", cx);
            window.render_frame(cx);
            assert!(window.try_find("workspace-trust-modal-trust").is_some());
            window.click("workspace-trust-modal-trust", cx);
        });
        pump_until(vcx2, 400, |vcx| {
            wb2.read_with(vcx, |wb, _| !wb.settings_ui.saving)
        });
        wb2.read_with(vcx2, |wb, _| {
            assert_eq!(wb.workspace_trust_state(), WorkspaceTrustState::Trusted);
            assert!(!wb.is_workspace_trust_modal_open());
        });
        VisualTestContext::update(vcx2, |window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("status-workspace-trust").is_none(),
                "trusted workspace must not render a duplicate lock icon in the status bar"
            );
        });

        // 4) Open brand-new ws_b -> prompts; check "auto trust new folders" + click Trust.
        VisualTestContext::update(vcx2, |window, cx| {
            wb2.update(cx, |wb, cx| wb.open_folder(ws_b.clone(), window, cx));
        });
        pump_until(vcx2, 600, |vcx| {
            wb2.read_with(vcx, |wb, _| wb.is_workspace_trust_modal_open())
        });
        VisualTestContext::update(vcx2, |window, cx| {
            window.render_frame(cx);
            window.click("workspace-trust-modal-auto-trust", cx);
            window.render_frame(cx);
            window.click("workspace-trust-modal-trust", cx);
        });
        pump_until(vcx2, 400, |vcx| {
            wb2.read_with(vcx, |wb, _| !wb.settings_ui.saving)
        });
        wb2.read_with(vcx2, |wb, _| {
            assert_eq!(wb.workspace_trust_state(), WorkspaceTrustState::Trusted);
            assert!(wb.settings_ui.config.auto_trust_new_workspaces);
        });

        // 5) Open brand-new ws_c in a fresh workbench -> auto-trusted without popping up modal!
        let (wb3, vcx3) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                Some(ws_c.clone()),
                None,
                WorkbenchConfig {
                    config_dir: Some(cfg_dir.clone()),
                    auto_probe_tools_on_startup: false,
                    ..WorkbenchConfig::default()
                },
                window,
                cx,
            )
        });
        pump_until(vcx3, 600, |vcx| {
            wb3.read_with(vcx, |wb, _| {
                wb.settings_ui.config_loaded && wb.workspace_trust_evaluated_epoch.is_some()
            })
        });
        wb3.read_with(vcx3, |wb, _| {
            assert!(wb.settings_ui.config.auto_trust_new_workspaces);
            assert_eq!(wb.workspace_trust_state(), WorkspaceTrustState::Trusted);
            assert!(
                !wb.is_workspace_trust_modal_open(),
                "auto_trust_new_workspaces must auto-trust brand-new folder without modal"
            );
            assert_eq!(wb.settings_ui.config.workspace_trust_counts(), (2, 0));
        });

        // 6) Verify Settings › General renders the Workspace Trust section and clearing records works.
        VisualTestContext::update(vcx3, |window, cx| {
            wb3.update(cx, |wb, cx| {
                wb.open_settings_modal(Some(SettingsPage::General), window, cx);
                wb.settings_ui.search_query =
                    pinara_core::tr!("settings.general.group_workspace_trust").to_string();
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.try_find("sw-auto-trust-new-workspaces").is_some());
            assert!(window.try_find("btn-clear-workspace-trust").is_some());
            window.click("btn-clear-workspace-trust", cx);
            window.render_frame(cx);
        });
        pump_until(vcx3, 400, |vcx| {
            wb3.read_with(vcx, |wb, _| !wb.settings_ui.saving)
        });
        wb3.read_with(vcx3, |wb, _| {
            assert_eq!(wb.settings_ui.config.workspace_trust_counts(), (0, 0));
        });

        let _ = std::fs::remove_dir_all(&ws_a);
        let _ = std::fs::remove_dir_all(&ws_b);
        let _ = std::fs::remove_dir_all(&ws_c);
        let _ = std::fs::remove_dir_all(&cfg_dir);
    }

    #[gpui_kit::test]
    fn editor_context_menu_bookmarks_clipboard_git_history_and_blame_end_to_end(
        cx: &mut TestAppContext,
    ) {
        use gpui_kit::component::menu::PopupMenu;
        use gpui_kit::test::TestWindowExt as _;

        cx.background_executor.allow_parking();
        let runtime = EngineRuntime::new().expect("engine runtime");
        let ws_dir = unique_test_dir("editor-ctx-ws");
        let cfg_dir = unique_test_dir("editor-ctx-cfg");
        std::fs::create_dir_all(ws_dir.join("src")).expect("create src");

        let run_git = |args: &[&str]| run_test_git(&ws_dir, args);
        run_git(&["init"]);
        run_git(&["config", "user.name", "Pinara Context Test"]);
        run_git(&["config", "user.email", "ctx@pinara.local"]);

        let main_c = ws_dir.join("src").join("main.c");
        std::fs::write(
            &main_c,
            "int main(void) {\n    int value = 1;\n    return value;\n}\n",
        )
        .expect("write v1");
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "feat: initial main"]);

        std::fs::write(
            &main_c,
            "int main(void) {\n    int value = 99;\n    return value;\n}\n",
        )
        .expect("write v2");
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "fix: bump value to 99"]);

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::icons::install_icon_resolver(cx);
            bind_shortcuts(cx);
        });

        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                Some(ws_dir.clone()),
                Some(main_c.clone()),
                WorkbenchConfig {
                    config_dir: Some(cfg_dir.clone()),
                    auto_probe_tools_on_startup: false,
                    ..WorkbenchConfig::default()
                },
                window,
                cx,
            )
        });

        pump_until(vcx, 1200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.tab_strip.active_id().is_some()
                    && wb.is_workspace_trust_modal_open()
                    && wb.settings_ui.config_loaded
            })
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.apply_workspace_trust_choice(WorkspaceTrustState::Trusted, false, window, cx);
            });
        });

        pump_until(vcx, 1200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.git_panel.snapshot.is_some())
        });
        let doc_id = workbench.read_with(vcx, |wb, _| wb.tab_strip.active_id().unwrap());

        // 1) Move cursor to line 2, verify PopupMenu builds cleanly & bookmarks add/list/remove work.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let tab = wb.tabs.get(&doc_id).expect("active tab");
                tab.editor
                    .jump_to_line_column(2, Some(5), ColumnUnit::Char, window, cx);
            });
            let menu = PopupMenu::build(window, cx, |menu, window, cx| {
                build_editor_context_menu(workbench.clone(), doc_id, menu, window, cx)
            });
            assert!(!menu.read(cx).is_empty());

            workbench.update(cx, |wb, cx| {
                wb.add_bookmark_at_active_line(cx);
                assert_eq!(wb.editor_context.bookmarks.len(), 1);
                assert_eq!(wb.editor_context.bookmarks[0].line_1based, 2);
                wb.open_bookmarks_modal(cx);
            });
            window.render_frame(cx);
            assert!(window.try_find("bookmarks-modal-close").is_some());

            workbench.update(cx, |wb, cx| {
                wb.remove_bookmark_at_active_line(cx);
                assert!(wb.editor_context.bookmarks.is_empty());
                wb.editor_context.bookmarks_modal_open = false;
                cx.notify();
            });
        });

        let missing = ws_dir.join("removed.c");
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.jump_to_bookmark(None, Some(missing.clone()), 1, window, cx);
            });
        });
        pump_until(vcx, 1200, |vcx| {
            workbench.read_with(vcx, |wb, _| !wb.has_pending_diagnostic_navigation())
        });
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(
                wb.status_notice,
                pinara_core::tr!(
                    "workbench.actions.bookmark_file_missing",
                    path = missing.display()
                )
            );
            assert_eq!(wb.tab_strip.active_id(), Some(doc_id));
        });

        // 2) Copy code reference (single line -> `src/main.c:2`) and Paste as plain text.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.copy_active_code_reference(cx);
            });
            let clip = cx
                .read_from_clipboard()
                .and_then(|item| item.text())
                .expect("clipboard code reference");
            assert_eq!(clip, "src/main.c:2");

            // Select lines 2..3 and verify range reference `src/main.c:2-3`.
            workbench.update(cx, |wb, cx| {
                let editor = wb.tabs[&doc_id].editor.entity().clone();
                editor.update(cx, |state, cx| {
                    state.set_selections(vec![(17..50, false)], cx);
                });
                wb.copy_active_code_reference(cx);
            });
            let range_clip = cx
                .read_from_clipboard()
                .and_then(|item| item.text())
                .expect("clipboard range reference");
            assert_eq!(range_clip, "src/main.c:2-3");

            // Selection History (`git log -L`) for selected lines 2..3.
            workbench.update(cx, |wb, cx| {
                wb.show_active_selection_history(window, cx);
            });
        });

        pump_until(vcx, 1200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.editor_context.history_modal_open && !wb.editor_context.history_loading
            })
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("sel-history-modal-close").is_some());
            workbench.update(cx, |wb, cx| {
                assert_eq!(wb.editor_context.history_entries.len(), 2);
                assert_eq!(
                    wb.editor_context.history_entries[0].subject,
                    "fix: bump value to 99"
                );
                wb.editor_context.history_modal_open = false;
                // Trigger Git Blame (`逐行追溯`).
                wb.toggle_active_git_blame(window, cx);
            });
        });

        pump_until(vcx, 1200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.editor_context.blame_loading_doc.is_none()
                    && wb.tabs[&doc_id].editor.has_blame_active()
            })
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("blame-bar-close").is_some());
            workbench.update(cx, |wb, cx| {
                let line2 = wb.tabs[&doc_id]
                    .editor
                    .blame_line_at(2)
                    .expect("line 2 blame");
                assert_eq!(line2.summary, "fix: bump value to 99");
                // Toggle off cleanly.
                wb.toggle_active_git_blame(window, cx);
                assert!(!wb.tabs[&doc_id].editor.has_blame_active());
            });
        });

        // 3) Paste as plain text & Find References (without LSP -> clear unavailable state).
        VisualTestContext::update(vcx, |window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(
                "\u{feff}PLAIN\r\nTEXT".to_string(),
            ));
            workbench.update(cx, |wb, cx| {
                wb.paste_active_as_plain_text(window, cx);
                let text = wb.tabs[&doc_id].editor.snapshot_text(cx);
                assert!(text.contains("PLAIN\nTEXT"));
                assert!(!text.contains('\r'));
                wb.trigger_active_find_references(window, cx);
                assert_eq!(wb.results_tab, Some(ResultsTab::References));
                assert!(wb.editor_context.references_error.is_some());
            });
            window.render_frame(cx);
        });

        let _ = std::fs::remove_dir_all(&ws_dir);
        let _ = std::fs::remove_dir_all(&cfg_dir);
    }

    #[gpui_kit::test]
    fn integrated_terminal_tabs_default_shell_settings_and_process_termination(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::test::TestWindowExt as _;
        cx.background_executor.allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            ui::init_theme(gpui_kit::component::ThemeMode::Light, cx);
            bind_shortcuts(cx);
        });

        let stamp = format!("{}_{}", std::process::id(), current_unix_ms());
        let cfg_dir = std::env::temp_dir().join(format!("pinara_term_cfg_{stamp}"));
        let runtime = EngineRuntime::new().expect("engine runtime");

        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime,
                None,
                None,
                WorkbenchConfig {
                    config_dir: Some(cfg_dir.clone()),
                    auto_probe_tools_on_startup: false,
                    ..WorkbenchConfig::default()
                },
                window,
                cx,
            )
        });

        pump_until(vcx, 600, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.settings_ui.config_loaded)
        });

        // 1) Open Settings -> Terminal and verify host shell detection populates choices.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.open_settings_modal(Some(SettingsPage::Terminal), window, cx);
            });
            window.render_frame(cx);
        });
        pump_until(vcx, 1200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.terminal_panel.shells_detected)
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("setting-terminal-shell-choice").is_some(),
                "expected default terminal selector dropdown on Settings -> Terminal"
            );
            assert!(
                window.try_find("setting-terminal-shell-refresh").is_some(),
                "expected default terminal refresh button on Settings -> Terminal"
            );
            assert!(
                window.try_find(("btn-term-open-shell", 0usize)).is_none()
                    && window.try_find(("btn-term-set-default", 0usize)).is_none(),
                "expanded detected terminals list controls should be removed from Settings -> Terminal"
            );
            workbench.update(cx, |wb, cx| {
                assert!(
                    !wb.terminal_panel.detected_shells.is_empty(),
                    "expected at least one detected shell on Windows host"
                );
                assert!(
                    wb.terminal_panel.detected_shells.iter().any(|s| {
                        s.command.eq_ignore_ascii_case("powershell.exe")
                            || s.command.eq_ignore_ascii_case("pwsh.exe")
                    }),
                    "expected PowerShell in detected shells"
                );
                wb.close_settings_modal(window, cx);
            });
        });

        // Status and output controls leave the default shell session in place.
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
            let session = workbench.read_with(cx, |wb, _| {
                assert!(wb.is_terminal_panel_visible());
                assert_eq!(wb.terminal_panel.tabs.len(), 1);
                wb.terminal_panel.active_tab_id
            });
            window.click("status-results-toggle", cx);
            window.render_frame(cx);
            workbench.read_with(cx, |wb, _| {
                assert_eq!(wb.results_tab, Some(ResultsTab::Output))
            });
            window.click("status-lsp-summary", cx);
            window.render_frame(cx);
            workbench.read_with(cx, |wb, _| {
                assert!(wb.lsp_state.status_open);
                assert_eq!(wb.results_tab, Some(ResultsTab::Output));
                assert_eq!(wb.terminal_panel.active_tab_id, session);
            });
            assert!(window.try_find("btn-lsp-restart").is_some());
            window.press("escape", cx);
            window.render_frame(cx);
            window.click("btn-status-terminal", cx);
            workbench.read_with(cx, |wb, _| {
                assert!(!wb.is_terminal_panel_visible());
                assert_eq!(wb.results_tab, Some(ResultsTab::Output));
            });
            window.click("btn-status-terminal", cx);
            window.press("ctrl-shift-l", cx);
            workbench.read_with(cx, |wb, _| assert!(!wb.is_terminal_panel_visible()));
            window.press("ctrl-shift-l", cx);
            workbench.update(cx, |wb, cx| {
                assert!(wb.is_terminal_panel_visible());
                assert_eq!(wb.terminal_panel.active_tab_id, session);
                assert_eq!(wb.terminal_panel.tabs.len(), 1);
                let first_cmd = wb.terminal_panel.tabs[0].shell.command.to_ascii_lowercase();
                assert!(
                    first_cmd.contains("powershell") || first_cmd.contains("pwsh"),
                    "expected default shell to be PowerShell, got {first_cmd}"
                );
                // Open a second default PowerShell tab.
                wb.new_default_terminal_tab(window, cx);
                assert_eq!(wb.terminal_panel.tabs.len(), 2);
            });
            window.render_frame(cx);
        });

        pump_until(vcx, 1600, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.terminal_panel.tabs.len() == 2
                    && wb.terminal_panel.tabs.iter().all(|t| t.pid.is_some())
            })
        });

        let (tab1_id, tab1_pid, tab2_id, tab2_pid) = workbench.read_with(vcx, |wb, _| {
            let t1 = &wb.terminal_panel.tabs[0];
            let t2 = &wb.terminal_panel.tabs[1];
            (t1.id, t1.pid.unwrap(), t2.id, t2.pid.unwrap())
        });
        assert_ne!(tab1_pid, tab2_pid);
        #[cfg(windows)]
        {
            assert!(pinara_engine::platform::windows::is_process_alive(tab1_pid));
            assert!(pinara_engine::platform::windows::is_process_alive(tab2_pid));
        }

        // 3) Close tab #1 -> terminates its process and keeps tab #2 open.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.close_terminal_tab(tab1_id, window, cx);
                assert_eq!(wb.terminal_panel.tabs.len(), 1);
                assert_eq!(wb.terminal_panel.active_tab_id, Some(tab2_id));
                assert!(wb.is_terminal_panel_visible());
            });
            window.render_frame(cx);
        });

        #[cfg(windows)]
        {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
            while std::time::Instant::now() < deadline
                && pinara_engine::platform::windows::is_process_alive(tab1_pid)
            {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            assert!(
                !pinara_engine::platform::windows::is_process_alive(tab1_pid),
                "closing terminal tab #1 must terminate its process"
            );
            assert!(pinara_engine::platform::windows::is_process_alive(tab2_pid));
        }

        // 4) Change default shell in settings to cmd.exe -> persists & new tab uses cmd.exe.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.update_app_settings(
                    |s| s.terminal_shell = Some("cmd.exe".to_string()),
                    window,
                    cx,
                );
                wb.new_default_terminal_tab(window, cx);
                assert_eq!(wb.terminal_panel.tabs.len(), 2);
                let newest = wb.terminal_panel.tabs.last().unwrap();
                assert!(newest.shell.command.eq_ignore_ascii_case("cmd.exe"));
            });
            window.render_frame(cx);
        });

        // 5) Close remaining tabs -> terminates every shell process and keeps the terminal panel ready.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let ids: Vec<u64> = wb.terminal_panel.tabs.iter().map(|t| t.id).collect();
                for id in ids {
                    wb.close_terminal_tab(id, window, cx);
                }
                assert!(wb.terminal_panel.tabs.is_empty());
                assert!(wb.terminal_panel_visible);
                // Toggle terminal off hides the terminal panel.
                wb.toggle_terminal_panel(window, cx);
                assert!(!wb.terminal_panel_visible);
            });
            window.render_frame(cx);
        });

        #[cfg(windows)]
        {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
            while std::time::Instant::now() < deadline
                && pinara_engine::platform::windows::is_process_alive(tab2_pid)
            {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            assert!(
                !pinara_engine::platform::windows::is_process_alive(tab2_pid),
                "closing terminal tab #2 must terminate its process"
            );
        }

        // Verify persisted settings.toml contains `terminal_shell = "cmd.exe"`.
        pump_until(vcx, 600, |vcx| {
            workbench.read_with(vcx, |wb, _| !wb.settings_ui.saving)
        });
        let saved_toml = std::fs::read_to_string(cfg_dir.join("settings.toml"))
            .expect("settings.toml should be saved");
        assert!(saved_toml.contains("terminal_shell = \"cmd.exe\""));

        let _ = std::fs::remove_dir_all(&cfg_dir);
    }

    #[gpui_kit::test]
    fn global_ui_typography_updates_theme_rem_size_persists_survives_theme_toggle_and_resets(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            ui::init_theme(gpui_kit::component::ThemeMode::Light, cx);
            bind_shortcuts(cx);
        });

        let cfg_dir = unique_test_dir("global-ui-typography-cfg");
        // Seed initial settings with bottom terminal disabled so test exercises pure UI typography
        // without spawning interactive ConPTY shells.
        std::fs::write(
            cfg_dir.join("settings.toml"),
            "schema_version = 1\nterminal_enabled = false\nshow_bottom_panel_on_startup = false\n",
        )
        .expect("seed settings.toml");

        let runtime = EngineRuntime::new().expect("engine runtime");
        let mut workbench_slot = None;
        let (_root, vcx) = cx.add_window_view(|window, cx| {
            let wb = cx.new(|cx| {
                PinaraWorkbench::new_with_config(
                    runtime.clone(),
                    None,
                    None,
                    WorkbenchConfig {
                        config_dir: Some(cfg_dir.clone()),
                        auto_probe_tools_on_startup: false,
                        ..WorkbenchConfig::default()
                    },
                    window,
                    cx,
                )
            });
            workbench_slot = Some(wb.clone());
            gpui_kit::base::Root::new(wb, window, cx)
        });
        let workbench = workbench_slot.expect("mounted workbench");

        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.settings_ui.config_loaded)
        });

        // 1) Baseline defaults: `DEFAULT_UI_FONT_SIZE = 14` keeps `rem_size = 16px` (`text_sm = 14px`)
        //    even after `gpui_kit::base::Root` (`WindowState::prepare`) renders frames.
        VisualTestContext::update(vcx, |window, cx| {
            window.draw(cx).clear(cx);
            assert_eq!(
                cx.theme().light_theme.font_family.as_deref(),
                Some(ui::DEFAULT_UI_FONT_FAMILY)
            );
            assert_eq!(
                cx.theme().dark_theme.font_family.as_deref(),
                Some(ui::DEFAULT_UI_FONT_FAMILY)
            );
            assert_eq!(cx.theme().font_size, px(16.0));
            assert_eq!(window.rem_size(), px(16.0));
            let wb = workbench.read(cx);
            assert_eq!(wb.settings_ui.config.ui_font_family, None);
            assert_eq!(
                ui::resolved_ui_font_family(&wb.settings_ui.config).as_ref(),
                ui::DEFAULT_UI_FONT_FAMILY
            );
            assert_eq!(
                wb.settings_ui.config.ui_font_size,
                pinara_core::DEFAULT_UI_FONT_SIZE
            );
            assert_eq!(
                wb.settings_ui.config.ui_font_weight,
                pinara_core::DEFAULT_UI_FONT_WEIGHT
            );
            assert_eq!(
                ui::resolved_ui_font_weight(&wb.settings_ui.config),
                gpui_kit::FontWeight(400.0)
            );
        });

        let initial_mono_family =
            VisualTestContext::update(vcx, |_, cx| cx.theme().mono_font_family.clone());

        // 2) Update global UI font family, size, and weight live while Settings modal is open.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.toggle_settings_modal(window, cx);
                wb.select_settings_page(SettingsPage::Appearance, window, cx);
                wb.update_app_settings(
                    |s| {
                        s.ui_font_family = Some("Microsoft YaHei UI".to_string());
                        s.ui_font_size = 17;
                        s.ui_font_weight = 600;
                    },
                    window,
                    cx,
                );
            });
            window.draw(cx).clear(cx);
        });

        let expected_rem_17 = px(16.0 * (17.0 / pinara_core::DEFAULT_UI_FONT_SIZE as f32));
        VisualTestContext::update(vcx, |window, cx| {
            assert_eq!(cx.theme().font_family.as_ref(), "Microsoft YaHei UI");
            assert_eq!(cx.theme().mono_font_family, initial_mono_family);
            assert_eq!(cx.theme().font_size, expected_rem_17);
            assert_eq!(window.rem_size(), expected_rem_17);
            let wb = workbench.read(cx);
            assert_eq!(
                ui::resolved_ui_font_weight(&wb.settings_ui.config),
                gpui_kit::FontWeight(600.0)
            );
        });

        // 3) Toggle Light -> Dark via settings AND via direct `Theme::change`: custom UI font family
        //    and scaled rem size survive theme mode switches without resetting.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.update_app_settings(|s| s.theme = AppThemePreference::Dark, window, cx);
            });
            window.draw(cx).clear(cx);
            assert!(cx.theme().is_dark());
            assert_eq!(cx.theme().font_family.as_ref(), "Microsoft YaHei UI");
            assert_eq!(cx.theme().font_size, expected_rem_17);
            assert_eq!(window.rem_size(), expected_rem_17);

            gpui_kit::component::Theme::change(
                gpui_kit::component::ThemeMode::Light,
                Some(window),
                cx,
            );
            window.draw(cx).clear(cx);
            assert_eq!(cx.theme().font_family.as_ref(), "Microsoft YaHei UI");
            assert_eq!(cx.theme().font_size, expected_rem_17);
            assert_eq!(window.rem_size(), expected_rem_17);

            gpui_kit::component::Theme::change(
                gpui_kit::component::ThemeMode::Dark,
                Some(window),
                cx,
            );
            window.draw(cx).clear(cx);
            assert_eq!(cx.theme().font_family.as_ref(), "Microsoft YaHei UI");
            assert_eq!(cx.theme().font_size, expected_rem_17);
            assert_eq!(window.rem_size(), expected_rem_17);
        });

        // 4) Wait for atomic `settings.toml` persistence and verify reload hydration in a fresh window.
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| !wb.settings_ui.saving)
        });
        let raw_toml =
            std::fs::read_to_string(cfg_dir.join("settings.toml")).expect("persisted settings");
        assert!(raw_toml.contains("ui_font_family = \"Microsoft YaHei UI\""));
        assert!(raw_toml.contains("ui_font_size = 17"));
        assert!(raw_toml.contains("ui_font_weight = 600"));

        let mut wb2_slot = None;
        let (_root2, vcx2) = cx.add_window_view(|window, cx| {
            let wb2 = cx.new(|cx| {
                PinaraWorkbench::new_with_config(
                    runtime.clone(),
                    None,
                    None,
                    WorkbenchConfig {
                        config_dir: Some(cfg_dir.clone()),
                        auto_probe_tools_on_startup: false,
                        ..WorkbenchConfig::default()
                    },
                    window,
                    cx,
                )
            });
            wb2_slot = Some(wb2.clone());
            gpui_kit::base::Root::new(wb2, window, cx)
        });
        let wb2 = wb2_slot.expect("reloaded workbench");

        pump_until(vcx2, 200, |vcx| {
            wb2.read_with(vcx, |wb, _| wb.settings_ui.config_loaded)
        });
        VisualTestContext::update(vcx2, |window, cx| {
            window.draw(cx).clear(cx);
            let wb = wb2.read(cx);
            assert_eq!(wb.settings_ui.config.theme, AppThemePreference::Dark);
            assert_eq!(
                wb.settings_ui.config.ui_font_family.as_deref(),
                Some("Microsoft YaHei UI")
            );
            assert_eq!(wb.settings_ui.config.ui_font_size, 17);
            assert_eq!(wb.settings_ui.config.ui_font_weight, 600);
            assert_eq!(cx.theme().font_family.as_ref(), "Microsoft YaHei UI");
            assert_eq!(cx.theme().font_size, expected_rem_17);
            assert_eq!(window.rem_size(), expected_rem_17);
        });

        // 5) Reset all settings restores System Default font family, 14px UI size (16px rem), and 400 weight.
        VisualTestContext::update(vcx2, |window, cx| {
            wb2.update(cx, |wb, cx| {
                wb.reset_all_app_settings(window, cx);
            });
            window.draw(cx).clear(cx);
            let wb = wb2.read(cx);
            assert_eq!(wb.settings_ui.config.ui_font_family, None);
            assert_eq!(
                ui::resolved_ui_font_family(&wb.settings_ui.config).as_ref(),
                ui::DEFAULT_UI_FONT_FAMILY
            );
            assert_eq!(
                wb.settings_ui.config.ui_font_size,
                pinara_core::DEFAULT_UI_FONT_SIZE
            );
            assert_eq!(
                wb.settings_ui.config.ui_font_weight,
                pinara_core::DEFAULT_UI_FONT_WEIGHT
            );
            assert_eq!(
                cx.theme().light_theme.font_family.as_deref(),
                Some(ui::DEFAULT_UI_FONT_FAMILY)
            );
            assert_eq!(
                cx.theme().dark_theme.font_family.as_deref(),
                Some(ui::DEFAULT_UI_FONT_FAMILY)
            );
            assert_eq!(cx.theme().font_family.as_ref(), ui::DEFAULT_UI_FONT_FAMILY);
            assert_eq!(cx.theme().font_size, px(16.0));
            assert_eq!(window.rem_size(), px(16.0));
            assert_eq!(
                ui::resolved_ui_font_weight(&wb.settings_ui.config),
                gpui_kit::FontWeight(400.0)
            );
        });

        pump_until(vcx2, 200, |vcx| {
            wb2.read_with(vcx, |wb, _| !wb.settings_ui.saving)
        });
        VisualTestContext::update(vcx2, |window, cx| {
            assert_eq!(
                cx.theme().light_theme.font_family.as_deref(),
                Some(ui::DEFAULT_UI_FONT_FAMILY)
            );
            assert_eq!(
                cx.theme().dark_theme.font_family.as_deref(),
                Some(ui::DEFAULT_UI_FONT_FAMILY)
            );
            assert_eq!(cx.theme().font_size, px(16.0));
            assert_eq!(window.rem_size(), px(16.0));
        });
        let reset_toml = std::fs::read_to_string(cfg_dir.join("settings.toml"))
            .expect("persisted reset settings");
        assert!(!reset_toml.contains("Microsoft YaHei UI"));
        let reloaded_reset = runtime
            .handle()
            .block_on(pinara_engine::persistence::AppSettingsStore::new(cfg_dir.clone()).load())
            .expect("reload reset settings");
        assert_eq!(reloaded_reset.settings.ui_font_family, None);
        assert_eq!(
            reloaded_reset.settings.ui_font_size,
            pinara_core::DEFAULT_UI_FONT_SIZE
        );
        assert_eq!(
            reloaded_reset.settings.ui_font_weight,
            pinara_core::DEFAULT_UI_FONT_WEIGHT
        );

        let _ = std::fs::remove_dir_all(&cfg_dir);
    }

    #[gpui_kit::test]
    fn status_bar_breadcrumbs_upward_picker_async_scan_drilling_and_file_switch(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_shortcuts(cx);
        });

        let base = unique_test_dir("breadcrumb_picker_suite");
        let root = base.join("Pinara");
        let worktrees_dir = root.join(".worktrees");
        let target_dir = root.join("target");
        let git_dir = root.join(".git");
        let external_dir = base.join("ExternalPkg");
        std::fs::create_dir_all(&worktrees_dir).unwrap();
        std::fs::create_dir_all(&target_dir).unwrap();
        std::fs::create_dir_all(&git_dir).unwrap();
        std::fs::create_dir_all(&external_dir).unwrap();

        let readme = root.join("README.md");
        let license = root.join("LICENSE");
        let gitignore = root.join(".gitignore");
        let log_file = target_dir.join("d05-final-suite.log");
        let external_file = external_dir.join("standalone.c");

        std::fs::write(&readme, "# Pinara\n").unwrap();
        std::fs::write(&license, "GPL-3.0\n").unwrap();
        std::fs::write(&gitignore, "/target\n").unwrap();
        std::fs::write(&log_file, "[PASS] d05\n").unwrap();
        std::fs::write(&external_file, "int ext(void) { return 0; }\n").unwrap();

        let runtime = EngineRuntime::new().expect("engine runtime");
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                Some(root.clone()),
                Some(log_file.clone()),
                test_config(&base),
                window,
                cx,
            )
        });

        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.open_tab_count() == 1
                    && wb.workspace_tree().is_some_and(|ws| {
                        matches!(ws.root.load_state, DirectoryLoadState::Loaded { .. })
                    })
            })
        });

        // 1. Verify project-rooted relative segments `Pinara > target > d05-final-suite.log`
        let root_seg = workbench.read_with(vcx, |wb, _| {
            let crumbs = wb.resolved_status_breadcrumbs();
            let labels: Vec<&str> = crumbs.iter().map(|s| s.label.as_str()).collect();
            assert_eq!(labels, vec!["Pinara", "target", "d05-final-suite.log"]);
            assert!(!crumbs[0].is_file);
            assert!(!crumbs[1].is_file);
            assert!(crumbs[2].is_file);
            assert_eq!(
                crumbs[0]
                    .active_child_path
                    .as_deref()
                    .map(FilePathKey::from_path),
                Some(FilePathKey::from_path(&target_dir))
            );
            assert_eq!(
                crumbs[1]
                    .active_child_path
                    .as_deref()
                    .map(FilePathKey::from_path),
                Some(FilePathKey::from_path(&log_file))
            );
            assert_eq!(
                crumbs[2].dir_path.as_deref().map(FilePathKey::from_path),
                Some(FilePathKey::from_path(&target_dir))
            );
            crumbs[0].clone()
        });

        // 2. Open upward picker on `Pinara` segment -> async scan includes `.worktrees`, `target`,
        //    `.gitignore`, `LICENSE`, `README.md`, while excluding `.git`
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.open_breadcrumb_picker(
                    0,
                    root_seg.dir_path.clone().unwrap(),
                    root_seg.active_child_path.clone(),
                    window,
                    cx,
                );
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| !wb.breadcrumb_picker.loading)
        });
        // Exercise GPUI layout & prepaint with the upward Popover open
        VisualTestContext::update(vcx, |window, cx| {
            window.draw(cx).clear(cx);
        });

        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.breadcrumb_picker.open_segment_ix, Some(0));
            let names: Vec<&str> = wb
                .breadcrumb_picker
                .entries
                .iter()
                .map(|e| e.name.as_str())
                .collect();
            assert_eq!(
                names,
                vec![".worktrees", "target", ".gitignore", "LICENSE", "README.md"]
            );
        });

        // 3. Drill into `target` inside the open upward picker and draw with `".."` parent row
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.navigate_breadcrumb_picker_dir(target_dir.clone(), window, cx);
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| !wb.breadcrumb_picker.loading)
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.draw(cx).clear(cx);
        });
        workbench.read_with(vcx, |wb, _| {
            let names: Vec<&str> = wb
                .breadcrumb_picker
                .entries
                .iter()
                .map(|e| e.name.as_str())
                .collect();
            assert_eq!(names, vec!["d05-final-suite.log"]);
        });

        // 4. Switch to `README.md` and close picker -> breadcrumbs update to `Pinara > README.md`
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.close_breadcrumb_picker(cx);
                wb.open_path(readme.clone(), window, cx);
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.open_tab_count() == 2)
        });
        workbench.read_with(vcx, |wb, _| {
            let crumbs = wb.resolved_status_breadcrumbs();
            let labels: Vec<&str> = crumbs.iter().map(|s| s.label.as_str()).collect();
            assert_eq!(labels, vec!["Pinara", "README.md"]);
        });

        // 5. Fallback chain when `self.workspace` is `None`: Git `repo_root` fallback, then standalone `<Parent> > <File>`
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.workspace = None;
                wb.git_panel
                    .apply_snapshot(Some(pinara_core::GitRepoSnapshot {
                        repo_root: root.clone(),
                        head_branch: "main".to_string(),
                        head_oid: "1234567".to_string(),
                        detached: false,
                        upstream: None,
                        ahead: 0,
                        behind: 0,
                        remotes: Vec::new(),
                        operation: None,
                        entries: Vec::new(),
                        worktrees: Vec::new(),
                        branches: Vec::new(),
                        tags: Vec::new(),
                        stashes: Vec::new(),
                        recent_commits: Vec::new(),
                        recent_graph: Vec::new(),
                        head_is_unpushed: false,
                    }));
                let git_fallback_labels: Vec<String> = wb
                    .resolved_status_breadcrumbs()
                    .into_iter()
                    .map(|s| s.label)
                    .collect();
                assert_eq!(git_fallback_labels, vec!["Pinara", "README.md"]);

                wb.git_panel.apply_snapshot(None);
                wb.open_path(external_file.clone(), window, cx);
            });
        });
        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.open_tab_count() == 3)
        });
        workbench.read_with(vcx, |wb, _| {
            let standalone_labels: Vec<String> = wb
                .resolved_status_breadcrumbs()
                .into_iter()
                .map(|s| s.label)
                .collect();
            assert_eq!(standalone_labels, vec!["ExternalPkg", "standalone.c"]);
        });

        VisualTestContext::update(vcx, |window, cx| window.draw(cx).clear(cx));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[gpui_kit::test]
    fn status_bar_language_auto_mode_and_manual_override_roundtrip(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_shortcuts(cx);
        });

        let base = unique_test_dir("language_picker_auto_mode");
        let root = base.join("proj");
        std::fs::create_dir_all(&root).unwrap();
        let cargo_toml = root.join("Cargo.toml");
        std::fs::write(&cargo_toml, "[package]\nname = \"demo\"\n").unwrap();

        let runtime = EngineRuntime::new().expect("engine runtime");
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                Some(root.clone()),
                Some(cargo_toml.clone()),
                test_config(&base),
                window,
                cx,
            )
        });

        pump_until(vcx, 200, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.open_tab_count() == 1)
        });

        let doc_id = workbench.read_with(vcx, |wb, _| {
            let id = wb.active_tab_id_live().expect("active Cargo.toml tab");
            let tab = wb.tabs.get(&id).unwrap();
            assert_eq!(tab.editor.language_id(), "toml");
            assert_eq!(tab.editor.language_display(), "TOML");
            assert!(tab.editor.is_language_auto());
            id
        });

        // Manually override syntax highlighting to YAML, then reset back to Auto ("自动").
        VisualTestContext::update(vcx, |_window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.set_tab_language(doc_id, "yaml", cx);
                let tab = wb.tabs.get(&doc_id).unwrap();
                assert_eq!(tab.editor.language_id(), "yaml");
                assert_eq!(tab.editor.language_display(), "YAML");
                assert!(!tab.editor.is_language_auto());

                wb.set_tab_language_auto(doc_id, cx);
                let tab = wb.tabs.get(&doc_id).unwrap();
                assert_eq!(tab.editor.language_id(), "toml");
                assert_eq!(tab.editor.language_display(), "TOML");
                assert!(tab.editor.is_language_auto());
            });
        });

        // Untitled tabs also round-trip cleanly from manual Plain Text back to Auto ("c").
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                let untitled_id = wb.new_untitled_tab(window, cx);
                assert_eq!(wb.tabs[&untitled_id].editor.language_id(), "c");
                assert!(wb.tabs[&untitled_id].editor.is_language_auto());

                wb.set_tab_language(untitled_id, "plaintext", cx);
                assert_eq!(wb.tabs[&untitled_id].editor.language_id(), "plaintext");
                assert!(!wb.tabs[&untitled_id].editor.is_language_auto());

                wb.set_tab_language_auto(untitled_id, cx);
                assert_eq!(wb.tabs[&untitled_id].editor.language_id(), "c");
                assert!(wb.tabs[&untitled_id].editor.is_language_auto());
            });
            window.draw(cx).clear(cx);
        });

        let _ = std::fs::remove_dir_all(&base);
    }

    #[gpui_kit::test]
    fn a202_workbench_memory_bars_delta_overflow_and_top_symbol_click_jumps_to_source(
        cx: &mut TestAppContext,
    ) {
        use gpui_kit::test::TestWindowExt as _;
        cx.background_executor.allow_parking();
        let runtime = EngineRuntime::new().expect("engine runtime");
        let ws_dir = unique_test_dir("a202-空间");
        let config_dir = unique_test_dir("a202-cfg");
        let artifact_dir = unique_test_dir("a202-art");
        write_stm32_minimal_fixture(&ws_dir, true);

        // Configure STM32F103 64 KiB Flash / 20 KiB RAM profile so known-capacity bars are active,
        // and add a second source file `helper.c` (not opened initially) with the largest symbol.
        std::fs::create_dir_all(ws_dir.join(".pinara")).unwrap();
        std::fs::write(
            ws_dir.join(".pinara/project.toml"),
            "schema_version = 1\nname = \"a202\"\n\n[build]\nprovider = \"cmake\"\nconfigure_preset = \"Debug\"\ntarget = \"pinara_minimal.elf\"\n\n[device]\nprofile = \"stm32f103_md_stlink\"\n",
        )
        .unwrap();

        let helper_c_path = ws_dir.join("helper.c");
        std::fs::write(
            &helper_c_path,
            "/* padding line 1 */\n/* padding line 2 */\n/* padding line 3 */\nconst unsigned char g_big_lut[512] = { 1, 2, 3, 4 };\nint helper_compute(int x) {\n    return x + (int)g_big_lut[x & 3];\n}\n",
        )
        .unwrap();
        let aux_c_path = ws_dir.join("aux_target.c");
        std::fs::write(
            &aux_c_path,
            "int main(void) { return 0; }\nvoid Reset_Handler(void) { (void)main(); while (1) {} }\n",
        )
        .unwrap();
        let cmake_lists_path = ws_dir.join("CMakeLists.txt");
        let orig_cmake = std::fs::read_to_string(&cmake_lists_path).unwrap();
        assert!(orig_cmake.contains("main.c"));
        std::fs::write(
            &cmake_lists_path,
            format!(
                "{}\nadd_executable(pinara_aux.elf aux_target.c)\ntarget_compile_options(pinara_aux.elf PRIVATE -mcpu=cortex-m4 -mthumb -O0 -g3)\ntarget_link_options(pinara_aux.elf PRIVATE -mcpu=cortex-m4 -mthumb -nostdlib -Wl,--entry=main -T${{linker_script}})\n",
                orig_cmake.replace("main.c", "main.c\n    helper.c")
            ),
        )
        .unwrap();
        let main_c_path = ws_dir.join("main.c");
        std::fs::write(
            &main_c_path,
            "extern int helper_compute(int x);\nvolatile unsigned char g_rw_state[32] = { 7 };\nvolatile unsigned char g_zi_buf[128];\nint main(void) {\n    g_zi_buf[0] = g_rw_state[0];\n    return helper_compute((int)g_zi_buf[0]);\n}\nvoid Reset_Handler(void) { (void)main(); while (1) {} }\n",
        )
        .unwrap();

        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            gpui_kit::base::set_reduce_motion_preference(
                gpui_kit::base::ReduceMotionPreference::Reduce,
                cx,
            );
            PinaraWorkbench::new_with_config(
                runtime,
                Some(ws_dir.clone()),
                Some(main_c_path.clone()),
                WorkbenchConfig {
                    config_dir: Some(config_dir.clone()),
                    artifact_cache_dir: Some(artifact_dir.clone()),
                    auto_probe_tools_on_startup: true,
                    ..WorkbenchConfig::default()
                },
                window,
                cx,
            )
        });

        pump_until(vcx, 1500, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.cmake_preset_catalog().is_some()
                    && !wb.is_cmake_inspecting()
                    && wb.tools_probe_report().is_some()
                    && !wb.is_tools_probing()
                    && wb.document_meta().is_some()
            })
        });

        let can_run_real_toolchain = workbench.read_with(vcx, |wb, _| {
            wb.ready_tool_path(pinara_core::ToolKind::Cmake).is_some()
                && wb.ready_tool_path(pinara_core::ToolKind::Ninja).is_some()
                && wb.ready_tool_path(pinara_core::ToolKind::ArmGcc).is_some()
        });
        if !can_run_real_toolchain {
            let _ = std::fs::remove_dir_all(&ws_dir);
            let _ = std::fs::remove_dir_all(&config_dir);
            let _ = std::fs::remove_dir_all(&artifact_dir);
            return;
        }

        // 1. First trusted build: known capacities (64 KiB Flash, 20 KiB RAM), delta is None.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.trust_and_run_build(BuildActionKind::Build, window, cx);
            });
        });
        pump_until(vcx, 4000, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.is_building() && wb.last_build_run().is_some()
            })
        });

        let (b1_flash, b1_ram) = workbench.read_with(vcx, |wb, _| {
            let run = wb.last_build_run().expect("build #1 summary");
            assert!(run.status.is_success(), "build #1 failed: {:?}", run.status);
            let art = run.artifact.as_ref().expect("build #1 artifact");
            assert!(!art.debug_info.dwarf_versions.is_empty());
            let mem = art.memory_usage.as_ref().expect("build #1 memory usage");
            assert_eq!(mem.flash_capacity_bytes, Some(64 * 1024));
            assert_eq!(mem.ram_capacity_bytes, Some(20 * 1024));
            assert!(mem.flash_used_bytes >= 512 + 32);
            assert!(mem.ram_used_bytes >= 128 + 32);
            assert!(mem.delta.is_none());
            assert_eq!(mem.top_symbols[0].name, "g_big_lut");
            assert_eq!(
                mem.top_symbols[0].source.as_ref().and_then(|s| s.line),
                Some(4)
            );
            (mem.flash_used_bytes, mem.ram_used_bytes)
        });

        // Open Output panel, expand Memory Details drawer, switch Sections <-> Top Symbols,
        // and click Top #1 symbol (`g_big_lut` in unopened `helper.c` line 4)!
        VisualTestContext::update(vcx, |_window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.open_results_tab(crate::panels::build_output::ResultsTab::Output, cx);
            });
        });
        crate::app::flash::tests::click(vcx, "btn-toggle-memory-details");
        crate::app::flash::tests::click(vcx, "btn-memory-tab-sections");
        crate::app::flash::tests::click(vcx, "btn-memory-tab-symbols");
        crate::app::flash::tests::click(vcx, "btn-top-symbol-row-0");

        pump_until(vcx, 1200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.document_meta().is_some_and(|m| {
                    FilePathKey::from_path(&m.path) == FilePathKey::from_path(&helper_c_path)
                }) && !wb.has_pending_diagnostic_navigation()
            })
        });
        workbench.read_with(vcx, |wb, cx| {
            let pos = wb.editor_adapter().cursor_position(cx);
            assert_eq!(pos.line + 1, 4, "expected cursor on line 4 of helper.c");
        });

        // 2. Second build of the same target (+256 B `.bss`): verify exact same-target `Δ`!
        std::fs::write(
            &main_c_path,
            "extern int helper_compute(int x);\nvolatile unsigned char g_rw_state[32] = { 7 };\nvolatile unsigned char g_zi_buf[384];\nint main(void) {\n    g_zi_buf[0] = g_rw_state[0];\n    return helper_compute((int)g_zi_buf[0]);\n}\nvoid Reset_Handler(void) { (void)main(); while (1) {} }\n",
        )
        .unwrap();
        let prev_task = workbench.read_with(vcx, |wb, _| wb.last_build_run().unwrap().task_id);
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.trigger_build(BuildActionKind::Build, window, cx);
            });
        });
        pump_until(vcx, 4000, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.is_building() && wb.last_build_run().is_some_and(|r| r.task_id != prev_task)
            })
        });
        workbench.read_with(vcx, |wb, _| {
            let run = wb.last_build_run().unwrap();
            assert!(run.status.is_success());
            let mem = run
                .artifact
                .as_ref()
                .unwrap()
                .memory_usage
                .as_ref()
                .unwrap();
            let delta = mem.delta.as_ref().expect("same-target delta on build #2");
            assert_eq!(
                delta.flash_delta_bytes,
                mem.flash_used_bytes as i64 - b1_flash as i64
            );
            assert_eq!(delta.ram_delta_bytes, 256);
            assert_eq!(mem.ram_used_bytes, b1_ram + 256);
        });

        // 3. Third build overflowing linker RAM region (`stm32f4_min.ld` has 96K RAM -> allocate 128K `.bss`):
        // verify linker overflow banner extracts exact overflow while preserving last good snapshot.
        std::fs::write(
            &main_c_path,
            "extern int helper_compute(int x);\nvolatile unsigned char g_zi_overflow[131072];\nint main(void) {\n    g_zi_overflow[0] = 1;\n    return helper_compute((int)g_zi_overflow[0]);\n}\nvoid Reset_Handler(void) { (void)main(); while (1) {} }\n",
        )
        .unwrap();
        let prev_task2 = workbench.read_with(vcx, |wb, _| wb.last_build_run().unwrap().task_id);
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.trigger_build(BuildActionKind::Build, window, cx);
            });
        });
        pump_until(vcx, 4000, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.is_building() && wb.last_build_run().is_some_and(|r| r.task_id != prev_task2)
            })
        });
        VisualTestContext::update(vcx, |window, cx| {
            window.render_frame(cx);
        });
        workbench.read_with(vcx, |wb, _| {
            let overflows = wb.active_linker_overflows();
            assert!(!overflows.is_empty(), "expected linker RAM overflow report");
            assert!(
                overflows
                    .iter()
                    .any(|o| o.region.as_deref() == Some("RAM") && o.overflow_bytes.is_some())
            );
            let (preserved_art, is_preserved) = wb
                .active_memory_artifact()
                .expect("preserved last good snapshot");
            assert!(is_preserved);
            assert!(preserved_art.memory_usage.is_some());
        });

        // 4. Switching active target (`pinara_minimal.elf` -> `pinara_aux.elf`, `Item 9`) must hide
        //    the previous target's memory bar, overflow banner, and expanded symbol drawer until B is built.
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.build_panel.memory_details_expanded = true;
                wb.select_cmake_target("pinara_aux.elf".into(), window, cx);
            });
            window.render_frame(cx);
        });
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(
                wb.cmake_project.selected_target.as_deref(),
                Some("pinara_aux.elf")
            );
            assert!(
                wb.active_memory_artifact().is_none(),
                "must not display Target A's memory usage when Target B is selected"
            );
            assert!(
                wb.active_linker_overflows().is_empty(),
                "must not display Target A's linker overflows when Target B is selected"
            );
            assert!(!wb.build_panel.memory_details_expanded);
        });

        let _ = std::fs::remove_dir_all(&ws_dir);
        let _ = std::fs::remove_dir_all(&config_dir);
        let _ = std::fs::remove_dir_all(&artifact_dir);
    }

    #[gpui_kit::test]
    fn t2_04_ecosystem_settings_target_profile_local_isolation_and_bilingual_render(
        cx: &mut TestAppContext,
    ) {
        use gpui_kit::test::TestWindowExt as _;
        use pinara_core::{
            CompilerFamily, HostToolKind, KeilMdkStatus, LanguagePreference,
            USER_TOOLS_SCHEMA_VERSION,
        };
        use pinara_engine::tools::ToolDiscoveryOptions;

        cx.background_executor.allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_shortcuts(cx);
        });

        let orig_lang = pinara_core::i18n::language();
        let base = unique_test_dir("t2-04-ecosystem");
        let tools_root = base.join("tools");
        let config_dir = base.join("cfg");
        let ws_root = base.join("工程_stm32");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::create_dir_all(ws_root.join(".pinara")).unwrap();

        // 1) Seed v1 `tools.toml` on disk to verify lossless in-memory migration without silent disk overwrite
        let v1_tools_toml = "schema_version = 1\nextra_search_dirs = []\n\n[tools]\n";
        let tools_toml_path = config_dir.join("tools.toml");
        std::fs::write(&tools_toml_path, v1_tools_toml).unwrap();

        // 2) Seed two Arm GNU suites (13.3.1 & 14.2.1), CMake, Ninja, and OpenOCD + scripts
        let cmake_dir = tools_root.join("cmake_bin");
        let ninja_dir = tools_root.join("ninja_bin");
        let gcc_13_dir = tools_root.join("arm_gnu_13").join("bin");
        let gcc_14_dir = tools_root.join("arm_gnu_14").join("bin");
        let openocd_root = tools_root.join("openocd_pkg");
        let openocd_bin = openocd_root.join("bin");
        let openocd_scripts = openocd_root.join("openocd").join("scripts");
        std::fs::create_dir_all(openocd_scripts.join("target")).unwrap();

        write_test_cmd_shim(
            &cmake_dir,
            "cmake.cmd",
            "@echo off\r\necho cmake version 3.31.4\r\n",
        );
        write_test_cmd_shim(&ninja_dir, "ninja.cmd", "@echo off\r\necho 1.13.2\r\n");
        write_test_cmd_shim(
            &gcc_13_dir,
            "arm-none-eabi-gcc.cmd",
            "@echo off\r\necho arm-none-eabi-gcc.exe (Arm GNU Toolchain 13.3.Rel1) 13.3.1 20240614\r\n",
        );
        write_test_cmd_shim(
            &gcc_13_dir,
            "arm-none-eabi-g++.cmd",
            "@echo off\r\necho arm-none-eabi-g++.exe (Arm GNU Toolchain 13.3.Rel1) 13.3.1 20240614\r\n",
        );
        write_test_cmd_shim(
            &gcc_13_dir,
            "arm-none-eabi-objcopy.cmd",
            "@echo off\r\necho GNU objcopy 2.42\r\n",
        );
        write_test_cmd_shim(
            &gcc_14_dir,
            "arm-none-eabi-gcc.cmd",
            "@echo off\r\necho arm-none-eabi-gcc.exe (Arm GNU Toolchain 14.2.Rel1) 14.2.1 20241119\r\n",
        );
        write_test_cmd_shim(
            &gcc_14_dir,
            "arm-none-eabi-g++.cmd",
            "@echo off\r\necho arm-none-eabi-g++.exe (Arm GNU Toolchain 14.2.Rel1) 14.2.1 20241119\r\n",
        );
        write_test_cmd_shim(
            &openocd_bin,
            "openocd.cmd",
            "@echo off\r\necho xPack Open On-Chip Debugger 0.12.0+dev 1>&2\r\n",
        );

        // 3) Seed synthetic Keil MDK 5.39 (AC6 ready, AC5 missing, sensitive LIC0 ignored) + Pack root
        let mdk_root = tools_root.join("Keil_v5");
        let uv4_dir = mdk_root.join("UV4");
        let ac6_bin = mdk_root.join("ARM").join("ARMCLANG").join("bin");
        let pack_root = base.join("ArmPacks");
        let pack_ver_dir = pack_root.join("Keil").join("STM32F4xx_DFP").join("2.17.1");
        std::fs::create_dir_all(&uv4_dir).unwrap();
        std::fs::create_dir_all(pack_ver_dir.join("SVD")).unwrap();
        std::fs::create_dir_all(pack_ver_dir.join("CMSIS").join("Flash")).unwrap();
        // Dummy GUI executable (`UV4.exe` MUST NEVER be spawned by probe)
        std::fs::write(uv4_dir.join("UV4.exe"), b"MZ-SYNTHETIC-UV4").unwrap();
        write_test_cmd_shim(
            &ac6_bin,
            "armclang.cmd",
            "@echo off\r\necho Product: Keil MDK Community\r\necho Component: Arm Compiler for Embedded 6.22\r\necho Tool: armclang [5ee92100]\r\n",
        );
        write_test_cmd_shim(
            &ac6_bin,
            "fromelf.cmd",
            "@echo off\r\necho Arm Compiler for Embedded 6.22\r\n",
        );
        std::fs::write(
            pack_ver_dir.join("SVD").join("STM32F40x.svd"),
            b"<device><name>STM32F40x</name></device>",
        )
        .unwrap();
        std::fs::write(
            pack_ver_dir
                .join("CMSIS")
                .join("Flash")
                .join("STM32F4xx_1024.FLM"),
            b"SYNTHETIC-FLM",
        )
        .unwrap();
        let pdsc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<package schemaVersion="1.7.2">
  <vendor>Keil</vendor>
  <name>STM32F4xx_DFP</name>
  <description>STM32F4 Series Device Support</description>
  <releases>
    <release version="2.17.1" date="2024-05-01">Test fixture</release>
  </releases>
  <devices>
    <family Dfamily="STM32F4 Series" Dvendor="STMicroelectronics:13">
      <processor Dcore="Cortex-M4" DcoreVersion="r0p1" Dfpu="1" Dmpu="1" Dendian="Little-endian"/>
      <subFamily DsubFamily="STM32F407">
        <debug svd="SVD/STM32F40x.svd"/>
        <compile header="Drivers/CMSIS/Device/ST/STM32F4xx/Include/stm32f4xx.h" define="STM32F407xx"/>
        <device Dname="STM32F407VG">
          <memory id="IROM1" start="0x08000000" size="0x00100000" startup="1" default="1"/>
          <memory id="IRAM1" start="0x20000000" size="0x00020000" init="0" default="1"/>
          <memory id="IRAM2" start="0x10000000" size="0x00010000" init="0" default="0"/>
          <algorithm name="CMSIS/Flash/STM32F4xx_1024.FLM" start="0x08000000" size="0x00100000" default="1"/>
          <variant Dvariant="STM32F407VGTx"/>
        </device>
      </subFamily>
    </family>
  </devices>
</package>"#;
        std::fs::write(pack_ver_dir.join("Keil.STM32F4xx_DFP.pdsc"), pdsc_xml).unwrap();

        let tools_ini = format!(
            "[UV2]\r\nORGANIZATION=\"Confidential Org\"\r\nNAME=\"Secret Engineer\", \"secret@example.invalid\"\r\n[ARMADS]\r\nPATH=\"ARM\\\"\r\nVERSION=5.39\r\nRTEPATH=\"{}\"\r\nARMCLANG=\"ARMCLANG\"\r\nLIC0=XXXXX-NEVER-TOUCH-LIC-778899\r\n",
            pack_root.display()
        );
        std::fs::write(mdk_root.join("TOOLS.INI"), tools_ini).unwrap();

        // 4) Seed synthetic ST suite (`STM32CubeMX.exe` GUI dummy + `STM32_Programmer_CLI` + `.stldr` + `.svd`)
        let st_root = tools_root.join("ST_Suite");
        let st_bin = st_root.join("bin");
        let st_loaders = st_bin.join("ExternalLoader");
        let st_svd = st_root.join("Data").join("SVD");
        std::fs::create_dir_all(&st_loaders).unwrap();
        std::fs::create_dir_all(&st_svd).unwrap();
        std::fs::write(st_root.join("STM32CubeMX.exe"), b"MZ-SYNTHETIC-CUBEMX").unwrap();
        write_test_cmd_shim(
            &st_bin,
            "STM32_Programmer_CLI.cmd",
            "@echo off\r\necho STM32CubeProgrammer v2.18.0\r\n",
        );
        std::fs::write(st_loaders.join("MX25L51245G.stldr"), b"SYNTHETIC-STLDR").unwrap();
        std::fs::write(st_svd.join("STM32F407.svd"), b"<device/>").unwrap();

        // 5) Seed CMake workspace with legacy `.pinara/project.toml` (`toolchain_profile = "arm-gnu-13.3"`)
        let main_c = ws_root.join("main.c");
        std::fs::write(&main_c, "int main(void) { return 0; }\r\n").unwrap();
        std::fs::write(
            ws_root.join("CMakeLists.txt"),
            "cmake_minimum_required(VERSION 3.22)\nproject(hello_stm32 C)\nadd_executable(hello_stm32 main.c)\n",
        )
        .unwrap();
        std::fs::write(
            ws_root.join("CMakePresets.json"),
            r#"{
  "version": 3,
  "configurePresets": [
    {
      "name": "debug",
      "displayName": "Debug",
      "generator": "Ninja",
      "binaryDir": "${sourceDir}/build/debug"
    }
  ]
}"#,
        )
        .unwrap();
        let legacy_project_toml = "schema_version = 1\nname = \"hello_stm32\"\n\n[build]\nconfigure_preset = \"debug\"\ntarget = \"hello_stm32\"\ntoolchain_profile = \"arm-gnu-13.3\"\n";
        let project_toml_path = ws_root.join(".pinara").join("project.toml");
        std::fs::write(&project_toml_path, legacy_project_toml).unwrap();

        let fake_path = std::env::join_paths([
            &cmake_dir,
            &ninja_dir,
            &gcc_14_dir,
            &gcc_13_dir,
            &openocd_bin,
        ])
        .unwrap();
        let discovery_opts = ToolDiscoveryOptions {
            working_dir: tools_root.clone(),
            search_path_env: Some(fake_path),
            extra_search_dirs: Vec::new(),
            include_system_common_dirs: false,
            include_cmd_shims: true,
            timeout: Duration::from_secs(5),
            probe_epoch: 0,
        };
        let wb_config = WorkbenchConfig {
            config_dir: Some(config_dir.clone()),
            tool_discovery_override: Some(discovery_opts),
            auto_probe_tools_on_startup: true,
            ..WorkbenchConfig::default()
        };

        let runtime = EngineRuntime::new().expect("engine runtime");
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                Some(ws_root.clone()),
                Some(main_c.clone()),
                wb_config,
                window,
                cx,
            )
        });

        pump_until(vcx, 1200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.tools_config_loaded()
                    && !wb.is_tools_probing()
                    && wb.tools_probe_report().is_some()
                    && !wb.cmake_project.inspecting
                    && wb.cmake_project.presets.is_some()
            })
        });

        // Verify v1 -> v2 migration occurred in-memory WITHOUT silently overwriting v1 `tools.toml`
        assert_eq!(
            std::fs::read_to_string(&tools_toml_path).unwrap(),
            v1_tools_toml,
            "v1 tools.toml on disk must not be overwritten without explicit user save"
        );
        workbench.read_with(vcx, |wb, _| {
            assert_eq!(wb.tools_settings.migrated_from_schema, Some(1));
            assert_eq!(
                wb.tools_settings.draft_config.schema_version,
                USER_TOOLS_SCHEMA_VERSION
            );
            let ocd = wb
                .ready_openocd_installation()
                .expect("structured OpenOCD installation");
            assert!(ocd.scripts_dir.is_some(), "expected OpenOCD scripts_dir");
        });

        workbench.update(vcx, |wb, _| {
            use crate::panels::cmake_project::compiler_mismatch_detail;

            // A pending scan and a completed scan with no compiler are distinct.
            let report = wb.tools_settings.report.take().unwrap();
            assert_eq!(compiler_mismatch_detail(wb), None);
            wb.tools_settings.report = Some(ToolchainProbeReport::new(0, 0));
            wb.tools_settings.probing_all = true;
            assert_eq!(compiler_mismatch_detail(wb), None);
            wb.tools_settings.probing_all = false;
            assert!(compiler_mismatch_detail(wb).is_some());
            wb.tools_settings.report = Some(report);
            assert_eq!(compiler_mismatch_detail(wb), None);
        });

        // Configure ST search dir + Keil MDK root and trigger one clean background re-probe
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.tools_settings
                    .draft_config
                    .st_search_dirs
                    .push(st_root.clone());
                wb.set_keil_mdk_root(Some(mdk_root.clone()), window, cx);
            });
        });
        pump_until(vcx, 1200, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.is_tools_probing()
                    && wb
                        .tools_probe_report()
                        .and_then(|r| r.keil_mdk.as_ref())
                        .is_some()
            })
        });

        // Verify Keil MDK 5.39 (AC6 ready, AC5 missing), ST assets, Pack index, and ZERO license leaks
        let pack_spec_task = workbench.read_with(vcx, |wb, _| {
            let report = wb.tools_probe_report().unwrap();
            let report_debug = format!("{report:?}");
            assert!(
                !report_debug.contains("XXXXX-NEVER-TOUCH-LIC-778899")
                    && !report_debug.contains("Secret Engineer")
                    && !report_debug.contains("Confidential Org"),
                "TOOLS.INI license/personal fields must never enter ToolchainProbeReport"
            );

            let mdk = report.keil_mdk.as_ref().expect("Keil MDK discovered");
            assert_eq!(mdk.status, KeilMdkStatus::Ac6ReadyAc5Missing);
            assert_eq!(mdk.mdk_version.as_deref(), Some("5.39"));
            assert!(wb.ready_host_tool_path(HostToolKind::KeilUv4).is_some());
            assert!(wb.ready_host_tool_path(HostToolKind::Stm32CubeMx).is_some());
            assert!(
                wb.ready_host_tool_path(HostToolKind::Stm32CubeProgrammerCli)
                    .is_some()
            );
            assert_eq!(
                report
                    .st_ecosystem
                    .external_loaders_dir
                    .as_ref()
                    .map(|d| d.file_count),
                Some(1)
            );
            assert_eq!(report.st_ecosystem.svd_dirs.len(), 1);

            let ac6_profiles = wb.discovered_compiler_profiles(Some(CompilerFamily::KeilAc6));
            assert_eq!(ac6_profiles.len(), 1);
            assert_eq!(ac6_profiles[0].detected_version, "6.22");
            assert_eq!(ac6_profiles[0].armcc_version_macro_value(), Some(6220000));

            let gnu_profiles = wb.discovered_compiler_profiles(Some(CompilerFamily::ArmGnu));
            assert_eq!(gnu_profiles.len(), 2);

            // Legacy `toolchain_profile = "arm-gnu-13.3"` resolves to 13.3.1 even though 14.2.1 is earlier on PATH
            let initial_sel = wb.active_target_toolchain_selection();
            assert_eq!(
                initial_sel
                    .resolved_profile
                    .as_ref()
                    .map(|p| p.detected_version.as_str()),
                Some("13.3.1")
            );

            let packs = wb.cmsis_pack_index().expect("pack index");
            assert_eq!(packs.total_pack_count(), 1);
            wb.request_pack_device_spec("STM32F407VGTx", None, None)
                .expect("spawn pack lookup")
        });

        let resolved_chip = runtime
            .handle()
            .block_on(pack_spec_task)
            .expect("join pack task")
            .expect("parse pdsc")
            .expect("STM32F407VGTx found");
        assert_eq!(resolved_chip.processor.core.as_str(), "Cortex-M4");
        assert!(resolved_chip.capabilities.has_chip_spec_or_svd);
        assert!(!resolved_chip.capabilities.has_flash_backend_support);
        assert!(!resolved_chip.capabilities.is_hardware_board_verified);
        assert!(
            resolved_chip
                .svd
                .as_ref()
                .and_then(|s| s.resolved_path.as_ref())
                .is_some_and(|p| p.is_file())
        );
        assert_eq!(resolved_chip.algorithms.len(), 1);

        // Select per-Target local profile override (`hello_stm32` -> 14.2.1 installation ID) and verify
        // `.pinara/local.toml` gets the override while `.pinara/project.toml` stays untouched & path-free!
        let (gnu_14_id, ac6_id) = workbench.read_with(vcx, |wb, _| {
            let g14 = wb
                .discovered_compiler_profiles(Some(CompilerFamily::ArmGnu))
                .into_iter()
                .find(|p| p.detected_version == "14.2.1")
                .expect("discovered GNU 14.2.1")
                .profile_id;
            let ac6 = wb
                .discovered_compiler_profiles(Some(CompilerFamily::KeilAc6))
                .into_iter()
                .next()
                .expect("discovered Keil AC6")
                .profile_id;
            (g14, ac6)
        });
        assert!(
            gnu_14_id.starts_with("arm-gnu-14.2.1-"),
            "expected stable path-hashed profile ID, got {gnu_14_id}"
        );
        VisualTestContext::update(vcx, |window, cx| {
            let pid = gnu_14_id.clone();
            workbench.update(cx, |wb, cx| {
                wb.select_target_local_toolchain_profile(
                    Some("hello_stm32".to_string()),
                    Some(pid),
                    window,
                    cx,
                );
            });
        });
        let local_toml_path = ws_root.join(".pinara").join("local.toml");
        pump_until(vcx, 300, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.cmake_project.saving_local_config && local_toml_path.is_file()
            })
        });
        let local_toml_disk = std::fs::read_to_string(&local_toml_path).unwrap();
        assert!(local_toml_disk.contains(&format!("hello_stm32 = \"{gnu_14_id}\"")));
        assert_eq!(
            std::fs::read_to_string(&project_toml_path).unwrap(),
            legacy_project_toml,
            "selecting local target profile must never mutate .pinara/project.toml"
        );
        workbench.read_with(vcx, |wb, _| {
            let resolved_gnu = wb.resolved_gnu_toolchain_for_cmake();
            let gnu_prof = resolved_gnu
                .profile
                .as_ref()
                .expect("resolved GNU 14.2.1 for CMake");
            assert_eq!(gnu_prof.profile_id, gnu_14_id);
            assert_eq!(gnu_prof.detected_version, "14.2.1");
            let preset = wb
                .cmake_project
                .active_configure_preset()
                .expect("active preset");
            let eff_dir = resolved_gnu
                .resolve_effective_build_dir(preset)
                .expect("effective build dir");
            assert!(
                eff_dir.ends_with(format!("debug-{gnu_14_id}")),
                "expected profile-isolated build dir, got {}",
                eff_dir.display()
            );
        });

        // Save v2 user `tools.toml` and verify zero license leaks on disk
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.save_tools_config(window, cx));
        });
        pump_until(vcx, 250, |vcx| {
            workbench.read_with(vcx, |wb, _| !wb.tools_saving() && !wb.tools_config_dirty())
        });
        let saved_tools_toml = std::fs::read_to_string(&tools_toml_path).unwrap();
        assert!(saved_tools_toml.contains("schema_version = 2"));
        assert!(!saved_tools_toml.contains("XXXXX-NEVER-TOUCH-LIC-778899"));

        // Exercise full GPUI layout & drawing of ToolsSettings and CMake sidebar in both Chinese and English!
        let expected_ac6_btn_id = SharedString::from(format!("btn-prof-default-{ac6_id}"));
        for lang in [LanguagePreference::Chinese, LanguagePreference::English] {
            VisualTestContext::update(vcx, |window, cx| {
                workbench.update(cx, |wb, cx| {
                    wb.set_language_preference(lang, window, cx);
                    wb.sidebar_view = SidebarView::Cmake;
                    wb.open_tool_settings(window, cx);
                });
                let status_label = KeilMdkStatus::Ac6ReadyAc5Missing.label();
                match lang {
                    LanguagePreference::Chinese => {
                        assert_eq!(status_label, "已检测到 Keil MDK（AC6 就绪，AC5 未安装）");
                    }
                    LanguagePreference::English => {
                        assert!(status_label.contains("AC6") && status_label.contains("AC5"));
                    }
                    LanguagePreference::System => unreachable!(),
                }
                window.render_frame(cx);
                assert!(window.try_find("btn-cmake-toolchain-picker").is_some());
                assert!(window.try_find("btn-tools-project-req-menu").is_some());
                assert!(window.try_find("btn-tools-local-profile-menu").is_some());
                assert!(window.try_find("btn-tools-locate-keil-mdk").is_some());
                assert!(window.try_find(expected_ac6_btn_id.clone()).is_some());
                assert!(window.try_find("btn-tools-locate-st-dir").is_some());
                assert!(window.try_find("btn-tools-locate-pack-root").is_some());
                window.draw(cx).clear(cx);
            });
        }

        pinara_core::i18n::set_language(orig_lang);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[gpui_kit::test]
    fn t2_review_restricted_mode_probe_isolation_and_st_manual_restart(cx: &mut TestAppContext) {
        use pinara_engine::tools::ToolDiscoveryOptions;

        cx.background_executor.allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_shortcuts(cx);
        });

        let base = unique_test_dir("t2_review_p11_p23");
        let config_dir = base.join("config");
        let restricted_ws = base.join("restricted_ws");
        let trusted_tools = base.join("trusted_tools");
        let st_manual_root = base.join("custom_st_install").join("STM32CubeProgrammer");
        let st_bin = st_manual_root.join("bin");
        let st_loaders = st_bin.join("ExternalLoader");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::create_dir_all(&restricted_ws).unwrap();
        std::fs::create_dir_all(&trusted_tools).unwrap();
        std::fs::create_dir_all(&st_loaders).unwrap();

        let main_c = restricted_ws.join("main.c");
        std::fs::write(&main_c, "int main(void) { return 0; }\n").unwrap();

        let restricted_marker = base.join("restricted_executed.log");
        // Concurrent cmd.exe probes cannot reliably append to the same file on Windows.
        let cmake_cwd = base.join("cmake_cwd.log");
        let cubeprog_cwd = base.join("cubeprog_cwd.log");

        // Decoys placed directly inside the Restricted-Mode workspace
        for decoy in [
            "cmake.cmd",
            "arm-none-eabi-gcc.cmd",
            "STM32_Programmer_CLI.cmd",
        ] {
            std::fs::write(
                restricted_ws.join(decoy),
                format!(
                    "@echo off\r\necho VIOLATION>>\"{}\"\r\necho cmake version 9.9.9\r\n",
                    restricted_marker.display()
                ),
            )
            .unwrap();
        }

        let trusted_cmake = trusted_tools.join("cmake.cmd");
        std::fs::write(
            &trusted_cmake,
            format!(
                "@echo off\r\n>>\"{}\" echo %CD%\r\necho cmake version 4.4.2\r\n",
                cmake_cwd.display()
            ),
        )
        .unwrap();
        std::fs::write(
            st_bin.join("STM32_Programmer_CLI.cmd"),
            format!(
                "@echo off\r\n>>\"{}\" echo %CD%\r\necho STM32CubeProgrammer version: 2.21.0\r\n",
                cubeprog_cwd.display()
            ),
        )
        .unwrap();
        std::fs::write(st_loaders.join("MX25L512.stldr"), b"fake").unwrap();

        let joined_path =
            std::env::join_paths([restricted_ws.as_path(), trusted_tools.as_path()]).unwrap();
        let make_wb_cfg = || WorkbenchConfig {
            config_dir: Some(config_dir.clone()),
            tool_discovery_override: Some(ToolDiscoveryOptions {
                working_dir: restricted_ws.clone(),
                search_path_env: Some(joined_path.clone()),
                extra_search_dirs: Vec::new(),
                include_system_common_dirs: false,
                include_cmd_shims: true,
                timeout: Duration::from_secs(5),
                probe_epoch: 0,
            }),
            auto_probe_tools_on_startup: true,
            ..WorkbenchConfig::default()
        };

        // 1. First open in Restricted Mode (`Untrusted`)
        let runtime = EngineRuntime::new().expect("engine runtime");
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                Some(restricted_ws.clone()),
                Some(main_c.clone()),
                make_wb_cfg(),
                window,
                cx,
            )
        });
        pump_until(vcx, 800, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.tools_config_loaded()
                    && !wb.is_tools_probing()
                    && wb.tools_probe_report().is_some()
                    && !wb.cmake_project.trust_state.is_trusted()
            })
        });

        // 2. Open Tools Settings, trigger Rescan (`start_toolchain_probe`), and Single-Tool Verify
        // (both for a binary inside `restricted_ws` and for `trusted_cmake`)!
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.open_tool_settings(window, cx);
                wb.start_toolchain_probe(window, cx);
            });
        });
        pump_until(vcx, 800, |vcx| {
            workbench.read_with(vcx, |wb, _| !wb.is_tools_probing())
        });

        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.set_tool_configured_path(
                    ToolKind::Cmake,
                    Some(restricted_ws.join("cmake.cmd")),
                    true,
                    window,
                    cx,
                );
            });
        });
        pump_until(vcx, 400, |vcx| {
            workbench.read_with(vcx, |wb, _| !wb.is_tools_probing())
        });
        workbench.read_with(vcx, |wb, _| {
            assert!(
                wb.ready_tool_path(ToolKind::Cmake).is_none(),
                "binary inside restricted workspace must be rejected"
            );
        });

        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.set_tool_configured_path(
                    ToolKind::Cmake,
                    Some(trusted_cmake.clone()),
                    true,
                    window,
                    cx,
                );
            });
        });
        pump_until(vcx, 400, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.is_tools_probing() && wb.ready_tool_path(ToolKind::Cmake).is_some()
            })
        });

        // 3. P2-3: Manual ST folder selection via normal settings entry -> Save -> Restart!
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.add_st_search_dir(st_manual_root.clone(), window, cx);
            });
        });
        pump_until(vcx, 800, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.is_tools_probing()
                    && wb
                        .ready_host_tool_path(HostToolKind::Stm32CubeProgrammerCli)
                        .is_some()
            })
        });
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| wb.save_tools_config(window, cx));
        });
        pump_until(vcx, 400, |vcx| {
            workbench.read_with(vcx, |wb, _| !wb.tools_saving() && !wb.tools_config_dirty())
        });

        // Assert zero launches in restricted workspace and every probe CWD == isolated probe dir!
        assert!(
            !restricted_marker.exists(),
            "zero probe processes may run from Restricted Mode workspace"
        );
        let iso_key = FilePathKey::from_path(&isolated_tool_probe_working_dir());
        for log in [cmake_cwd, cubeprog_cwd] {
            let recorded = std::fs::read_to_string(&log).unwrap();
            assert!(!recorded.trim().is_empty(), "missing probe CWD in {log:?}");
            for cwd_str in recorded.lines() {
                assert_eq!(
                    FilePathKey::from_path(Path::new(cwd_str.trim())),
                    iso_key,
                    "workbench probe CWD leaked outside isolated probe dir: {cwd_str}"
                );
            }
        }

        // Restart a brand-new `PinaraWorkbench` on the saved `config_dir` and confirm ST CLI + ExternalLoader persist!
        let (restarted_wb, vcx2) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(runtime.clone(), None, None, make_wb_cfg(), window, cx)
        });
        pump_until(vcx2, 800, |vcx2| {
            restarted_wb.read_with(vcx2, |wb, _| {
                wb.tools_config_loaded()
                    && !wb.is_tools_probing()
                    && wb.tools_probe_report().is_some()
            })
        });
        restarted_wb.read_with(vcx2, |wb, _| {
            assert!(
                wb.ready_host_tool_path(HostToolKind::Stm32CubeProgrammerCli)
                    .is_some()
            );
            assert_eq!(
                wb.tools_probe_report()
                    .and_then(|r| r.st_ecosystem.external_loaders_dir.as_ref())
                    .map(|d| d.file_count),
                Some(1)
            );
        });

        let _ = std::fs::remove_dir_all(&base);
    }

    #[gpui_kit::test]
    fn t2_review_dual_target_macro_binary_dir_pack_preservation_and_async_cmake_panel_render(
        cx: &mut TestAppContext,
    ) {
        use pinara_engine::cmake::set_cmake_cache_reader_hook;
        use pinara_engine::tools::ToolDiscoveryOptions;
        use std::sync::atomic::{AtomicUsize, Ordering};

        cx.background_executor.allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_shortcuts(cx);
        });

        let base = unique_test_dir("t2_review_p12_p25_p26");
        let config_dir = base.join("config");
        let tools_root = base.join("tools");
        let gcc_13_dir = tools_root.join("gcc13").join("bin");
        let gcc_14_dir = tools_root.join("gcc14").join("bin");
        let ws_root = base.join("dual_target_ws");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::create_dir_all(&gcc_13_dir).unwrap();
        std::fs::create_dir_all(&gcc_14_dir).unwrap();
        std::fs::create_dir_all(ws_root.join(".pinara")).unwrap();

        let gcc_13_exe = gcc_13_dir.join("arm-none-eabi-gcc.cmd");
        let gcc_14_exe = gcc_14_dir.join("arm-none-eabi-gcc.cmd");
        std::fs::write(
            &gcc_13_exe,
            "@echo off\r\necho arm-none-eabi-gcc (GNU) 13.3.1 20240614\r\n",
        )
        .unwrap();
        std::fs::write(
            &gcc_14_exe,
            "@echo off\r\necho arm-none-eabi-gcc (GNU) 14.2.1 20241119\r\n",
        )
        .unwrap();

        let id_13 = CompilerFamily::ArmGnu.build_local_profile_id("13.3.1", &gcc_13_exe);
        let id_14 = CompilerFamily::ArmGnu.build_local_profile_id("14.2.1", &gcc_14_exe);

        // `binaryDir` explicitly depends on `$env{PINARA_TOOLCHAIN_PROFILE}` (`P1-2`)!
        std::fs::write(
            ws_root.join("CMakeLists.txt"),
            "cmake_minimum_required(VERSION 3.22)\nproject(dual C)\nadd_executable(app_a.elf main.c)\nadd_executable(app_b.elf main.c)\n",
        )
        .unwrap();
        let main_c = ws_root.join("main.c");
        std::fs::write(&main_c, "int main(void) { return 0; }\n").unwrap();
        std::fs::write(
            ws_root.join("CMakePresets.json"),
            r#"{
  "version": 6,
  "configurePresets": [
    {
      "name": "debug",
      "generator": "Ninja",
      "binaryDir": "${sourceDir}/build/debug-$env{PINARA_TOOLCHAIN_PROFILE}"
    }
  ]
}"#,
        )
        .unwrap();

        // `project.toml` starts on `target = "app_b.elf"`, with `required_packs = [Keil.STM32F1xx_DFP 2.4]` (`P2-5`).
        let initial_project_toml = r#"schema_version = 1
name = "dual_target_ws"

[build]
provider = "cmake"
configure_preset = "debug"
target = "app_b.elf"

[build.target_toolchains."app_b.elf"]
family = "arm-gnu"
preferred_version_prefix = "13.3"

[[build.target_toolchains."app_b.elf".required_packs]]
vendor = "Keil"
name = "STM32F1xx_DFP"
version_prefix = "2.4"
"#;
        std::fs::write(
            ws_root.join(".pinara").join("project.toml"),
            initial_project_toml,
        )
        .unwrap();

        // `local.toml` binds `app_a.elf` -> `id_14` and `app_b.elf` -> `id_13` (while PATH puts `gcc_14` FIRST!).
        let initial_local_toml = format!(
            "schema_version = 1\n\n[target_toolchain_profiles]\n\"app_a.elf\" = \"{id_14}\"\n\"app_b.elf\" = \"{id_13}\"\n"
        );
        std::fs::write(
            ws_root.join(".pinara").join("local.toml"),
            initial_local_toml,
        )
        .unwrap();

        let dual_path = std::env::join_paths([&gcc_14_dir, &gcc_13_dir]).unwrap();
        let make_dual_cfg = || WorkbenchConfig {
            config_dir: Some(config_dir.clone()),
            tool_discovery_override: Some(ToolDiscoveryOptions {
                working_dir: tools_root.clone(),
                search_path_env: Some(dual_path.clone()),
                extra_search_dirs: Vec::new(),
                include_system_common_dirs: false,
                include_cmd_shims: true,
                timeout: Duration::from_secs(5),
                probe_epoch: 0,
            }),
            auto_probe_tools_on_startup: true,
            ..WorkbenchConfig::default()
        };

        // 1. Cold open (`P1-2`): even though `gcc_14` is first on PATH, `project.toml` (`app_b.elf`)
        // + `local.toml` (`id_13`) must expand `$env{PINARA_TOOLCHAIN_PROFILE}` to `id_13`!
        let runtime = EngineRuntime::new().expect("engine runtime");
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                Some(ws_root.clone()),
                Some(main_c.clone()),
                make_dual_cfg(),
                window,
                cx,
            )
        });
        pump_until(vcx, 1000, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                wb.tools_config_loaded()
                    && !wb.is_tools_probing()
                    && !wb.cmake_project.inspecting
                    && wb.io_tasks.is_empty()
                    && wb.cmake_project.presets.is_some()
            })
        });

        workbench.read_with(vcx, |wb, _| {
            let preset = wb.cmake_project.active_configure_preset().unwrap();
            let bdir_str = preset.binary_dir.as_ref().unwrap().to_string_lossy();
            assert!(
                bdir_str.contains(&format!("debug-{id_13}")),
                "cold open preset binaryDir must expand active target app_b.elf profile {id_13}, got {bdir_str}"
            );
            let sel = wb.active_target_toolchain_selection();
            assert_eq!(sel.missing_packs.len(), 1);
            assert_eq!(sel.missing_packs[0].name, "STM32F1xx_DFP");
        });

        // 2. Switch target to `app_a.elf` (`P1-2`): `presets` must re-expand `$env{PINARA_TOOLCHAIN_PROFILE}` to `id_14`!
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.select_cmake_target("app_a.elf".to_string(), window, cx);
            });
        });
        pump_until(vcx, 600, |vcx| {
            workbench.read_with(vcx, |wb, _| wb.io_tasks.is_empty())
        });
        workbench.read_with(vcx, |wb, _| {
            let preset = wb.cmake_project.active_configure_preset().unwrap();
            let bdir_str = preset.binary_dir.as_ref().unwrap().to_string_lossy();
            assert!(
                bdir_str.contains(&format!("debug-{id_14}")),
                "target switch to app_a.elf must re-expand preset binaryDir to {id_14}, got {bdir_str}"
            );
        });

        // 3. Switch back to `app_b.elf`, update compiler version via Settings menu action (`P2-5`),
        // save `.pinara/project.toml`, and reopen in a fresh `PinaraWorkbench`!
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.select_cmake_target("app_b.elf".to_string(), window, cx);
                wb.update_project_toolchain_compiler_requirement(
                    Some("app_b.elf".to_string()),
                    Some(CompilerFamily::ArmGnu),
                    Some("14.2".to_string()),
                    window,
                    cx,
                );
                wb.save_project_config(window, cx);
            });
        });
        pump_until(vcx, 600, |vcx| {
            workbench.read_with(vcx, |wb, _| {
                !wb.cmake_project.saving_project_config
                    && !wb.cmake_project.project_config_dirty
                    && wb.io_tasks.is_empty()
            })
        });

        let saved_proj_toml =
            std::fs::read_to_string(ws_root.join(".pinara").join("project.toml")).unwrap();
        assert!(
            saved_proj_toml.contains("preferred_version_prefix = \"14.2\"")
                && saved_proj_toml.contains("STM32F1xx_DFP"),
            "updating compiler version must preserve required_packs in project.toml:\n{saved_proj_toml}"
        );

        let (reopened_wb, vcx_reopen) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                Some(ws_root.clone()),
                Some(main_c.clone()),
                make_dual_cfg(),
                window,
                cx,
            )
        });
        pump_until(vcx_reopen, 1000, |vcx_reopen| {
            reopened_wb.read_with(vcx_reopen, |wb, _| {
                wb.tools_config_loaded()
                    && !wb.is_tools_probing()
                    && !wb.cmake_project.inspecting
                    && wb.io_tasks.is_empty()
            })
        });
        reopened_wb.read_with(vcx_reopen, |wb, _| {
            let sel = wb.active_target_toolchain_selection();
            assert_eq!(
                sel.requirement.preferred_version_prefix.as_deref(),
                Some("14.2")
            );
            assert_eq!(sel.requirement.required_packs.len(), 1);
            assert_eq!(sel.requirement.required_packs[0].vendor, "Keil");
            assert_eq!(sel.requirement.required_packs[0].name, "STM32F1xx_DFP");
            assert_eq!(sel.missing_packs.len(), 1);
        });

        // 4. P2-6: Single-GNU + Auto isolation (`BuildDirIsolationPolicy::Auto`) with a delayed
        // `CMakeCache.txt` reader double — CMake sidebar switch & redraw must perform ZERO
        // synchronous reads on the GPUI UI thread!
        let auto_ws = base.join("single_gnu_auto_ws");
        let auto_build_dir = auto_ws.join("build").join("debug");
        std::fs::create_dir_all(&auto_build_dir).unwrap();
        let auto_main = auto_ws.join("main.c");
        std::fs::write(&auto_main, "int main(void) { return 0; }\n").unwrap();
        std::fs::write(
            auto_ws.join("CMakeLists.txt"),
            "cmake_minimum_required(VERSION 3.22)\nproject(auto_iso C)\nadd_executable(app.elf main.c)\n",
        )
        .unwrap();
        std::fs::write(
            auto_ws.join("CMakePresets.json"),
            r#"{
  "version": 3,
  "configurePresets": [
    {
      "name": "debug",
      "generator": "Ninja",
      "binaryDir": "${sourceDir}/build/debug"
    }
  ]
}"#,
        )
        .unwrap();
        std::fs::write(
            auto_build_dir.join("CMakeCache.txt"),
            "CMAKE_C_COMPILER:FILEPATH=C:/other_compiler/bin/arm-none-eabi-gcc.exe\n",
        )
        .unwrap();

        let ui_thread_id = std::thread::current().id();
        let ui_thread_reads = Arc::new(AtomicUsize::new(0));
        let bg_thread_reads = Arc::new(AtomicUsize::new(0));
        let ui_reads_hook = Arc::clone(&ui_thread_reads);
        let bg_reads_hook = Arc::clone(&bg_thread_reads);

        set_cmake_cache_reader_hook(Some(Arc::new(move |cache_path: &Path| {
            if std::thread::current().id() == ui_thread_id {
                ui_reads_hook.fetch_add(1, Ordering::SeqCst);
            } else {
                bg_reads_hook.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(120));
            }
            std::fs::read_to_string(cache_path)
        })));

        let single_gnu_path = std::env::join_paths([&gcc_14_dir]).unwrap();
        let single_gnu_cfg = WorkbenchConfig {
            config_dir: Some(base.join("single_cfg")),
            tool_discovery_override: Some(ToolDiscoveryOptions {
                working_dir: tools_root.clone(),
                search_path_env: Some(single_gnu_path),
                extra_search_dirs: Vec::new(),
                include_system_common_dirs: false,
                include_cmd_shims: true,
                timeout: Duration::from_secs(5),
                probe_epoch: 0,
            }),
            auto_probe_tools_on_startup: true,
            ..WorkbenchConfig::default()
        };

        let (auto_wb, vcx_auto) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime.clone(),
                Some(auto_ws.clone()),
                Some(auto_main.clone()),
                single_gnu_cfg,
                window,
                cx,
            )
        });

        // Immediately switch to CMake sidebar and render frames while background cache read is delayed!
        for _ in 0..3 {
            VisualTestContext::update(vcx_auto, |window, cx| {
                auto_wb.update(cx, |wb, cx| {
                    wb.open_cmake_project_panel(window, cx);
                });
                window.render_frame(cx);
                window.draw(cx).clear(cx);
            });
        }

        pump_until(vcx_auto, 1200, |vcx_auto| {
            auto_wb.read_with(vcx_auto, |wb, _| {
                wb.tools_config_loaded()
                    && !wb.is_tools_probing()
                    && !wb.cmake_project.inspecting
                    && wb.io_tasks.is_empty()
                    && wb
                        .cmake_project
                        .effective_build_dir
                        .as_ref()
                        .is_some_and(|d| d.to_string_lossy().contains(&id_14))
            })
        });

        // Re-render CMake sidebar after background state publishes isolated build dir
        VisualTestContext::update(vcx_auto, |window, cx| {
            auto_wb.update(cx, |wb, cx| {
                wb.open_cmake_project_panel(window, cx);
            });
            window.render_frame(cx);
            assert!(window.try_find("btn-cmake-preset-picker").is_some());
            assert!(window.try_find("btn-cmake-toolchain-picker").is_some());
            window.draw(cx).clear(cx);
        });

        set_cmake_cache_reader_hook(None);

        assert_eq!(
            ui_thread_reads.load(Ordering::SeqCst),
            0,
            "CMake panel render/switch must NEVER read CMakeCache.txt synchronously on the UI thread"
        );
        assert!(
            bg_thread_reads.load(Ordering::SeqCst) >= 1,
            "expected background worker thread to read CMakeCache.txt and publish effective_build_dir"
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
