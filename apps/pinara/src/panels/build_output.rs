use std::cmp::Reverse;
use std::collections::{HashSet, VecDeque};

use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    list::ListItem,
    menu::{DropdownMenu as _, PopupMenuItem},
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _,
    StyledText, Task, Window, div, px, relative,
};
use pinara_core::{
    BoundedLogBuffer, BuildActionKind, BuildArtifact, BuildLogStream, BuildRunSummary, BuildStage,
    BuildStatus, DebugUnavailableReason, DocumentId, ElfSectionUsage, ElfSymbolKind,
    ElfSymbolUsage, FirmwareMemoryUsage, LinkerOverflowReport, LogBufferLimits, MemoryAlertLevel,
    RegionMemoryUsage, SectionResidencyKind, TaskId, UnsavedFilesPolicy, default_parallel_jobs,
    format_display_path, format_memory_bytes, format_memory_delta, tr,
};
use pinara_engine::persistence::ArtifactPin;
use pinara_engine::process::CancelToken;

use crate::app::PinaraWorkbench;
use crate::icons::PinaraIcon;
use crate::motion;
use crate::panels::diagnostics::{DiagnosticsPanelState, render_diagnostics_body};
use crate::panels::editor_context::render_references_panel_body;
use crate::panels::git::render_git_log_view;
use crate::panels::log_highlight::{
    LogPalette, LogSeverity, LogTagCategory, ParsedLogLine, compute_background_body_highlights,
    compute_build_body_highlights, parse_background_log_line,
};
use crate::ui;

/// Maximum lines rendered simultaneously in the bottom scroll viewport (while `BoundedLogBuffer`
/// retains up to 20,000 lines / 4 MiB in memory).
const MAX_RENDERED_OUTPUT_LINES: usize = 300;

/// Background rows and their alert index share the same append/eviction lifecycle.
pub(crate) struct BackgroundLogBuffer {
    entries: VecDeque<BackgroundLogEntry>,
    alert_sequences: VecDeque<u64>,
    first_sequence: u64,
    next_sequence: u64,
}

struct BackgroundLogEntry {
    row: (u64, String),
    tag_len: Option<usize>,
    body_start: usize,
    category: LogTagCategory,
    severity: LogSeverity,
}

impl BackgroundLogEntry {
    fn parsed(&self) -> ParsedLogLine<'_> {
        ParsedLogLine {
            tag: self.tag_len.map(|len| &self.row.1[1..1 + len]),
            body: &self.row.1[self.body_start..],
            category: self.category,
            severity: self.severity,
        }
    }
}

impl BackgroundLogBuffer {
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: VecDeque::with_capacity(capacity),
            alert_sequences: VecDeque::new(),
            first_sequence: 0,
            next_sequence: 0,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn iter(&self) -> impl DoubleEndedIterator<Item = &(u64, String)> {
        self.entries.iter().map(|entry| &entry.row)
    }

    pub(crate) fn push_back(&mut self, entry: (u64, String)) {
        let parsed = parse_background_log_line(&entry.1);
        let tag_len = parsed.tag.map(str::len);
        let body_start = entry.1.len() - parsed.body.len();
        let category = parsed.category;
        let severity = parsed.severity;
        if severity.is_alert() {
            self.alert_sequences.push_back(self.next_sequence);
        }
        self.next_sequence += 1;
        self.entries.push_back(BackgroundLogEntry {
            row: entry,
            tag_len,
            body_start,
            category,
            severity,
        });
    }

    pub(crate) fn pop_front(&mut self) -> Option<(u64, String)> {
        let entry = self.entries.pop_front()?;
        if self.alert_sequences.front() == Some(&self.first_sequence) {
            self.alert_sequences.pop_front();
        }
        self.first_sequence += 1;
        Some(entry.row)
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.alert_sequences.clear();
        self.first_sequence = self.next_sequence;
    }

    fn alert_entries(&self) -> impl DoubleEndedIterator<Item = &BackgroundLogEntry> {
        self.alert_sequences
            .iter()
            .map(|seq| &self.entries[(seq - self.first_sequence) as usize])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultsTab {
    Output,
    Problems,
    References,
    GitHistory,
    Flash,
    Debug,
    Serial,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MemoryDetailsTab {
    #[default]
    TopSymbols,
    Sections,
}

/// State owned by `PinaraWorkbench` for M2 / B-02 (configure/build/cancel & bounded streaming logs).
pub struct BuildPanelState {
    pub build_epoch: u64,
    pub running: bool,
    pub started_at_ms: u64,
    pub current_stage: BuildStage,
    pub current_action: Option<BuildActionKind>,
    pub current_task_id: Option<TaskId>,
    pub active_cancel: Option<CancelToken>,
    pub build_task: Task<()>,
    pub log_drain_task: Task<()>,

    pub unsaved_policy: UnsavedFilesPolicy,
    pub pending_save_doc_ids: HashSet<DocumentId>,
    pub pending_build_after_save: Option<BuildActionKind>,
    pub parallel_jobs: usize,

    pub last_run: Option<BuildRunSummary>,
    /// Preserved across subsequent failed/cancelled builds until a newer build succeeds.
    pub last_successful_build: Option<BuildRunSummary>,
    /// Keeps the last successful artifact's snapshot out of cache retention for this session.
    pub artifact_pin: Option<ArtifactPin>,
    pub source_modified_during_build: bool,
    pub trust_gate_pending_action: Option<BuildActionKind>,

    pub log_buffer: BoundedLogBuffer,
    pub auto_scroll: bool,
    pub errors_only_filter: bool,
    pub log_scroll_handle: ScrollHandle,
    pub memory_details_expanded: bool,
    pub memory_details_tab: MemoryDetailsTab,
    pub memory_details_scroll_handle: ScrollHandle,
    pub linker_overflows: Vec<LinkerOverflowReport>,
    pub symbol_nav_generation: u64,
    pub symbol_nav_cancel: Option<CancelToken>,
    pub diagnostics: DiagnosticsPanelState,
}

impl Default for BuildPanelState {
    fn default() -> Self {
        Self::new()
    }
}

impl BuildPanelState {
    pub fn new() -> Self {
        let logical_cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        Self {
            build_epoch: 0,
            running: false,
            started_at_ms: 0,
            current_stage: BuildStage::Idle,
            current_action: None,
            current_task_id: None,
            active_cancel: None,
            build_task: Task::ready(()),
            log_drain_task: Task::ready(()),
            unsaved_policy: UnsavedFilesPolicy::SaveWorkspaceModified,
            pending_save_doc_ids: HashSet::new(),
            pending_build_after_save: None,
            parallel_jobs: default_parallel_jobs(logical_cpus),
            last_run: None,
            last_successful_build: None,
            artifact_pin: None,
            source_modified_during_build: false,
            trust_gate_pending_action: None,
            log_buffer: BoundedLogBuffer::new(LogBufferLimits::default()),
            auto_scroll: true,
            errors_only_filter: false,
            log_scroll_handle: ScrollHandle::new(),
            memory_details_expanded: false,
            memory_details_tab: MemoryDetailsTab::TopSymbols,
            memory_details_scroll_handle: ScrollHandle::new(),
            linker_overflows: Vec::new(),
            symbol_nav_generation: 0,
            symbol_nav_cancel: None,
            diagnostics: DiagnosticsPanelState::new(),
        }
    }

    pub fn cancel_active(&mut self) {
        if let Some(cancel) = self.active_cancel.take() {
            cancel.cancel();
        }
        if let Some(nav_cancel) = self.symbol_nav_cancel.take() {
            nav_cancel.cancel();
        }
        self.symbol_nav_generation = self.symbol_nav_generation.saturating_add(1);
        self.build_epoch = self.build_epoch.saturating_add(1);
        self.build_task = Task::ready(());
        self.log_drain_task = Task::ready(());
        self.running = false;
        self.pending_save_doc_ids.clear();
        self.pending_build_after_save = None;
        self.current_task_id = None;
    }

    pub fn reset_for_workspace(&mut self) {
        self.cancel_active();
        self.current_stage = BuildStage::Idle;
        self.current_action = None;
        self.last_run = None;
        self.last_successful_build = None;
        self.artifact_pin = None;
        self.source_modified_during_build = false;
        self.trust_gate_pending_action = None;
        self.memory_details_expanded = false;
        self.memory_details_tab = MemoryDetailsTab::TopSymbols;
        self.linker_overflows.clear();
        self.log_buffer.clear();
        self.diagnostics.clear();
    }

    fn run_matches_selection(
        run: &BuildRunSummary,
        selected_preset: Option<&str>,
        selected_target: Option<&str>,
    ) -> bool {
        let Some(preset) = selected_preset else {
            return false;
        };
        if run.preset_name != preset {
            return false;
        }
        if let Some(art) = &run.artifact
            && art.configure_preset != preset
        {
            return false;
        }
        match selected_target {
            Some(sel_target) => {
                run.target_name.as_deref() == Some(sel_target)
                    && run
                        .artifact
                        .as_ref()
                        .is_none_or(|a| a.target_name.as_deref() == Some(sel_target))
            }
            None => run.target_name.is_none(),
        }
    }

    /// Returns `(artifact, is_preserved_from_previous_run)` when static memory telemetry is available
    /// for the currently selected `(preset, target)`. Never shows another preset's or target's snapshot.
    pub fn active_memory_artifact(
        &self,
        selected_preset: Option<&str>,
        selected_target: Option<&str>,
    ) -> Option<(&BuildArtifact, bool)> {
        if let Some(last) = &self.last_run
            && Self::run_matches_selection(last, selected_preset, selected_target)
            && let Some(art) = &last.artifact
            && art.memory_usage.is_some()
        {
            return Some((art, false));
        }
        if let Some(ok) = &self.last_successful_build
            && Self::run_matches_selection(ok, selected_preset, selected_target)
            && let Some(art) = &ok.artifact
            && art.memory_usage.is_some()
        {
            let preserved = self
                .last_run
                .as_ref()
                .filter(|r| Self::run_matches_selection(r, selected_preset, selected_target))
                .is_some_and(|r| !r.status.is_success());
            return Some((art, preserved));
        }
        None
    }

    /// Precomputed linker memory overflow facts when the latest run for the active `(preset, target)`
    /// failed at link time (computed off-thread in `pinara-engine`; zero log concatenation on UI render).
    pub fn active_linker_overflows(
        &self,
        selected_preset: Option<&str>,
        selected_target: Option<&str>,
    ) -> &[LinkerOverflowReport] {
        let Some(last) = &self.last_run else {
            return &[];
        };
        if !Self::run_matches_selection(last, selected_preset, selected_target) {
            return &[];
        }
        if !matches!(last.status, BuildStatus::Failed { .. }) {
            return &[];
        }
        &self.linker_overflows
    }

    pub fn current_status(&self) -> BuildStatus {
        if self.running || self.pending_build_after_save.is_some() {
            return BuildStatus::Running {
                stage: self.current_stage,
            };
        }
        self.last_run
            .as_ref()
            .map(|r| r.status.clone())
            .unwrap_or(BuildStatus::Idle)
    }

    pub fn parallel_job_options() -> Vec<usize> {
        let max_cpus = std::thread::available_parallelism()
            .map(|n| n.get().clamp(1, 16))
            .unwrap_or(8);
        let mut options = Vec::with_capacity(5);
        for n in [1usize, 2, 4, 8, max_cpus] {
            if n <= max_cpus && !options.contains(&n) {
                options.push(n);
            }
        }
        options.sort_unstable();
        options
    }

    pub fn set_parallel_jobs(&mut self, jobs: usize) {
        let max_cpus = std::thread::available_parallelism()
            .map(|n| n.get().clamp(1, 16))
            .unwrap_or(8);
        self.parallel_jobs = jobs.clamp(1, max_cpus);
    }

    pub fn toggle_unsaved_policy(&mut self) {
        self.unsaved_policy = match self.unsaved_policy {
            UnsavedFilesPolicy::SaveWorkspaceModified => UnsavedFilesPolicy::SkipSave,
            UnsavedFilesPolicy::SkipSave => UnsavedFilesPolicy::SaveWorkspaceModified,
        };
    }

    pub fn status_badge_label(&self) -> String {
        match self.current_status() {
            BuildStatus::Idle => tr!("panels.build_output.status_idle").to_string(),
            BuildStatus::Running { stage } => {
                tr!("panels.build_output.status_running", stage = stage.label())
            }
            BuildStatus::Succeeded => tr!("panels.build_output.status_succeeded").to_string(),
            BuildStatus::SucceededWithWarnings => {
                tr!("panels.build_output.status_succeeded_warnings").to_string()
            }
            BuildStatus::Failed { kind, .. } => {
                tr!("panels.build_output.status_failed", kind = kind.label())
            }
            BuildStatus::Cancelled { .. } => {
                tr!("panels.build_output.status_cancelled").to_string()
            }
            BuildStatus::TimedOut { .. } => tr!("panels.build_output.status_timed_out").to_string(),
        }
    }
}

/// Reusable build parallelism dropdown picker (`并行 N 线程`) shared by the bottom panel and CMake sidebar.
#[inline(never)]
pub fn render_parallel_jobs_button(
    id: &'static str,
    anchor: Anchor,
    bp: &BuildPanelState,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let current = bp.parallel_jobs;
    let logical_cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let recommended = default_parallel_jobs(logical_cpus);
    let options = BuildPanelState::parallel_job_options();
    let max_opt = options.last().copied().unwrap_or(1);
    let view = cx.entity();

    Button::new(id)
        .outline()
        .xsmall()
        .compact()
        .dropdown_caret(true)
        .icon(PinaraIcon::Chip.sized(14.))
        .label(tr!("panels.build_output.jobs_label", jobs = current))
        .tooltip(tr!("panels.build_output.jobs_tooltip", jobs = current))
        .dropdown_menu_with_anchor(anchor, move |mut menu, _, _| {
            menu = menu.item(PopupMenuItem::label(tr!(
                "panels.build_output.jobs_menu_title"
            )));
            for &n in &options {
                let v = view.clone();
                let item_label = if n == 1 && max_opt > 1 {
                    tr!("panels.build_output.jobs_single").to_string()
                } else if n == recommended {
                    tr!("panels.build_output.jobs_recommended", jobs = n)
                } else if n == max_opt && max_opt > recommended {
                    tr!("panels.build_output.jobs_max", jobs = n)
                } else {
                    tr!("panels.build_output.jobs_count", jobs = n)
                };
                menu = menu.item(
                    PopupMenuItem::new(item_label)
                        .checked(current == n)
                        .on_click(move |_, _, cx| {
                            v.update(cx, |this, cx| {
                                this.set_build_parallel_jobs(n, cx);
                            });
                        }),
                );
            }
            menu
        })
        .into_any_element()
}

#[inline(never)]
pub fn render_results_panel(
    wb: &PinaraWorkbench,
    tab: ResultsTab,
    window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let header = render_results_header(wb, tab, cx);
    let body = match tab {
        ResultsTab::Output => render_output_body(wb, cx),
        ResultsTab::Problems => render_diagnostics_body(wb, window, cx),
        ResultsTab::References => render_references_panel_body(wb, window, cx),
        ResultsTab::GitHistory => render_git_log_view(wb, window, cx),
        ResultsTab::Flash => wb.render_flash_panel(cx),
        ResultsTab::Debug => wb.render_debug_panel(cx),
        ResultsTab::Serial => wb.render_serial_panel(window, cx),
    };
    v_flex()
        .id("pinara-results-panel")
        .size_full()
        .min_h_0()
        .child(header)
        .child(motion::tab_body_fade(
            ("results-tab-body", tab as usize),
            body,
        ))
        .into_any_element()
}

#[inline(never)]
fn render_results_header(
    wb: &PinaraWorkbench,
    tab: ResultsTab,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let mut tabs = h_flex().gap_1().items_center();
    let diag = &wb.build_panel.diagnostics.collection;
    let errors = diag.error_count();
    let warnings = diag.warning_count();
    let serial_badge = wb.serial_tab_badge(cx);
    for (kind, id, label) in [
        (
            ResultsTab::Output,
            "tab-results-output",
            tr!("panels.build_output.tab_output"),
        ),
        (
            ResultsTab::Flash,
            "tab-results-flash",
            tr!("panels.build_output.tab_flash"),
        ),
        (
            ResultsTab::Debug,
            "tab-results-debug",
            tr!("panels.build_output.tab_debug"),
        ),
        (
            ResultsTab::Serial,
            "tab-results-serial",
            tr!("panels.build_output.tab_serial"),
        ),
        (
            ResultsTab::Problems,
            "tab-results-problems",
            tr!("panels.build_output.tab_problems"),
        ),
        (
            ResultsTab::References,
            "tab-results-references",
            tr!("panels.build_output.tab_references"),
        ),
        (
            ResultsTab::GitHistory,
            "tab-results-history",
            tr!("panels.build_output.tab_git_history"),
        ),
    ] {
        if kind == ResultsTab::GitHistory
            && (!wb.settings_ui.config.git_enabled
                || wb.git_panel.snapshot.is_none()
                || wb.git_panel.log.open_in_editor)
        {
            continue;
        }
        if kind == ResultsTab::References
            && tab != kind
            && !wb.editor_context.references_loading
            && wb.editor_context.references_items.is_empty()
            && wb.editor_context.references_error.is_none()
        {
            continue;
        }
        let btn = Button::new(id)
            .ghost()
            .xsmall()
            .compact()
            .label(label)
            .when(kind == ResultsTab::Problems, |btn| {
                let badge = if errors > 0 {
                    Some((errors.to_string(), cx.theme().danger))
                } else if diag.has_unrecognized_failure_output {
                    Some(("!".into(), cx.theme().danger))
                } else if warnings > 0 {
                    Some((warnings.to_string(), cx.theme().warning))
                } else {
                    None
                };
                btn.tooltip(wb.build_panel.diagnostics.status_bar_label())
                    .when_some(badge, |btn, (text, color)| {
                        btn.child(ui::micro_badge(text, color.opacity(0.16), color))
                    })
            })
            .when(kind == ResultsTab::Serial, |btn| {
                btn.when_some(serial_badge.clone(), |btn, (text, color)| {
                    btn.child(ui::micro_badge(text, color.opacity(0.16), color))
                })
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                if kind == ResultsTab::GitHistory {
                    this.open_git_log_view(None, window, cx);
                } else {
                    this.open_results_tab(kind, cx);
                }
            }));
        tabs = tabs.child(ui::panel_tab(btn, tab == kind, cx));
    }
    h_flex()
        .w_full()
        .h(px(30.))
        .px_2p5()
        .gap_1()
        .flex_shrink_0()
        .items_center()
        .border_b_1()
        .border_color(cx.theme().border)
        .child(tabs)
        .child(div().flex_1())
        .children(wb.debug_inspection_expand_button(cx))
        .when(tab == ResultsTab::GitHistory, |row| {
            row.child(
                Button::new("git-log-placement-toggle")
                    .ghost()
                    .with_size(px(ui::ICON_BTN_TOOLBAR))
                    .icon(PinaraIcon::External)
                    .tooltip(tr!("panels.build_output.tooltip_move_git_log_to_editor"))
                    .on_click(
                        cx.listener(|this, _, window, cx| {
                            this.toggle_git_log_placement(window, cx)
                        }),
                    ),
            )
        })
        .child(
            Button::new("results-panel-collapse")
                .ghost()
                .with_size(px(ui::ICON_BTN_TOOLBAR))
                .icon(PinaraIcon::ChevronDown)
                .tooltip(tr!("panels.build_output.tooltip_collapse_panel"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.results_tab = None;
                    cx.notify();
                })),
        )
        .into_any_element()
}

#[inline(never)]
fn render_output_toolbar(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let theme = cx.theme();
    let muted_fg = theme.muted_foreground;
    let primary = theme.primary;
    let danger = theme.danger;
    let bp = &wb.build_panel;
    let is_running = bp.running || bp.pending_build_after_save.is_some();
    let auto_save_on = matches!(bp.unsaved_policy, UnsavedFilesPolicy::SaveWorkspaceModified);

    let can_build = wb.can_trigger_active_build() && !is_running;

    h_flex()
        .w_full()
        .gap_1()
        .px_2()
        .py(px(3.))
        .flex_wrap()
        .items_center()
        .border_b_1()
        .border_color(theme.border.opacity(0.75))
        .child(
            Button::new("btn-build-panel-build")
                .primary()
                .small()
                .compact()
                .disabled(!can_build)
                .loading(is_running)
                .icon(PinaraIcon::Play)
                .label(tr!("panels.build_output.btn_build"))
                .tooltip(tr!("panels.build_output.tooltip_build"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.trigger_build(BuildActionKind::Build, window, cx);
                })),
        )
        .child(
            Button::new("btn-build-panel-rebuild")
                .ghost()
                .xsmall()
                .compact()
                .disabled(!can_build)
                .icon(PinaraIcon::Rebuild.sized(14.))
                .label(tr!("panels.build_output.btn_rebuild"))
                .tooltip(tr!("panels.build_output.tooltip_rebuild"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.trigger_build(BuildActionKind::RebuildCleanFirst, window, cx);
                })),
        )
        .when(is_running, |row| {
            row.child(
                Button::new("btn-build-panel-cancel")
                    .danger()
                    .small()
                    .compact()
                    .icon(PinaraIcon::Stop)
                    .label(tr!("panels.build_output.btn_stop"))
                    .tooltip(tr!("panels.build_output.tooltip_stop"))
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.cancel_build(cx);
                    })),
            )
        })
        .child(ui::vdivider(cx))
        .when(!wb.cmake_project.project_config.build.is_esp_idf(), |row| {
            row.child(render_parallel_jobs_button(
                "btn-build-parallel-jobs",
                Anchor::BottomRight,
                bp,
                cx,
            ))
        })
        .child(
            Button::new("btn-build-unsaved-policy")
                .ghost()
                .xsmall()
                .compact()
                .when(auto_save_on, |b| b.bg(primary.opacity(0.12)))
                .icon(PinaraIcon::Save.sized(14.).text_color(if auto_save_on {
                    primary
                } else {
                    muted_fg
                }))
                .label(tr!("panels.build_output.btn_auto_save"))
                .text_color(if auto_save_on { primary } else { muted_fg })
                .tooltip(if auto_save_on {
                    tr!("panels.build_output.tooltip_auto_save_on")
                } else {
                    tr!("panels.build_output.tooltip_auto_save_off")
                })
                .on_click(cx.listener(|this, _, _window, cx| {
                    this.toggle_build_unsaved_policy(cx);
                })),
        )
        .child(
            Button::new("btn-build-errors-only")
                .ghost()
                .xsmall()
                .compact()
                .when(bp.errors_only_filter, |b| b.bg(danger.opacity(0.12)))
                .icon(
                    PinaraIcon::Filter
                        .sized(14.)
                        .text_color(if bp.errors_only_filter {
                            danger
                        } else {
                            muted_fg
                        }),
                )
                .label(tr!("panels.build_output.btn_errors_only"))
                .text_color(if bp.errors_only_filter {
                    danger
                } else {
                    muted_fg
                })
                .tooltip(if bp.errors_only_filter {
                    tr!("panels.build_output.tooltip_errors_only_on")
                } else {
                    tr!("panels.build_output.tooltip_errors_only_off")
                })
                .on_click(cx.listener(|this, _, _window, cx| {
                    this.toggle_build_errors_only(cx);
                })),
        )
        .child(
            Button::new("btn-build-auto-scroll")
                .ghost()
                .xsmall()
                .compact()
                .when(bp.auto_scroll, |b| b.bg(primary.opacity(0.12)))
                .icon(
                    PinaraIcon::FollowScroll
                        .sized(14.)
                        .text_color(if bp.auto_scroll { primary } else { muted_fg }),
                )
                .label(tr!("panels.build_output.btn_follow"))
                .text_color(if bp.auto_scroll { primary } else { muted_fg })
                .tooltip(if bp.auto_scroll {
                    tr!("panels.build_output.tooltip_follow_on")
                } else {
                    tr!("panels.build_output.tooltip_follow_off")
                })
                .on_click(cx.listener(|this, _, _window, cx| {
                    this.toggle_build_auto_scroll(cx);
                })),
        )
        .child(ui::vdivider(cx))
        .child(
            Button::new("btn-build-clear-log")
                .ghost()
                .with_size(px(ui::ICON_BTN_COMPACT))
                .icon(PinaraIcon::Trash.sized(15.).text_color(muted_fg))
                .tooltip(tr!("panels.build_output.tooltip_clear_output"))
                .on_click(cx.listener(|this, _, _window, cx| {
                    this.clear_output(cx);
                })),
        )
        .into_any_element()
}

#[inline(never)]
fn render_output_body(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let toolbar = render_output_toolbar(wb, cx);
    let banner = render_build_status_banner(wb, cx);
    let memory_strip = render_firmware_memory_strip(wb, cx);
    let logs = render_output_lines(wb, cx);

    v_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(toolbar)
        .children(banner)
        .children(memory_strip)
        .child(logs)
        .into_any_element()
}

#[inline(never)]
fn render_build_status_banner(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    let bp = &wb.build_panel;
    let border_color = cx.theme().border;
    let warn_bg = cx.theme().warning.opacity(0.10);
    let danger_bg = cx.theme().danger.opacity(0.10);
    let success_bg = cx.theme().success.opacity(0.08);
    let muted_fg = cx.theme().muted_foreground;

    if let Some(pending_action) = bp.trust_gate_pending_action {
        return Some(
            h_flex()
                .w_full()
                .px_3()
                .py_1()
                .gap_2()
                .justify_between()
                .items_center()
                .bg(warn_bg)
                .border_b_1()
                .border_color(border_color)
                .child(div().text_xs().child(tr!(
                    "panels.build_output.trust_gate_message",
                    action = pending_action.label()
                )))
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            Button::new("btn-trust-and-build-confirm")
                                .primary()
                                .xsmall()
                                .label(tr!(
                                    "panels.build_output.trust_gate_confirm",
                                    action = pending_action.label()
                                ))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.trust_and_run_build(pending_action, window, cx);
                                })),
                        )
                        .child(
                            Button::new("btn-trust-and-build-dismiss")
                                .ghost()
                                .xsmall()
                                .label(tr!("panels.build_output.btn_cancel"))
                                .on_click(cx.listener(|this, _, _window, cx| {
                                    this.dismiss_build_trust_gate(cx);
                                })),
                        ),
                )
                .into_any_element(),
        );
    }

    let mut summary_line: Option<(gpui_kit::Hsla, String)> = None;
    if let Some(last) = &bp.last_run {
        match &last.status {
            BuildStatus::Succeeded | BuildStatus::SucceededWithWarnings => {
                let with_warnings = matches!(last.status, BuildStatus::SucceededWithWarnings);
                let elf_text = last
                    .verified_elf
                    .as_ref()
                    .map(|e| {
                        format!(
                            " | ELF: {} ({} B, {}-bit {})",
                            e.path.display(),
                            e.byte_len,
                            if e.is_64bit { 64 } else { 32 },
                            e.machine_name
                        )
                    })
                    .unwrap_or_default();
                let artifact_text = last
                    .artifact
                    .as_ref()
                    .map(|a| {
                        let debug_warn = match a.debug_unavailable_reason() {
                            None | Some(DebugUnavailableReason::ModifiedDuringBuild) => "",
                            Some(DebugUnavailableReason::SplitDebugReference) => {
                                tr!("panels.build_output.debug_warn_split")
                            }
                            Some(DebugUnavailableReason::MissingDebugLine) => {
                                tr!("panels.build_output.debug_warn_no_line")
                            }
                            Some(DebugUnavailableReason::UnsupportedCompressedDebug) => {
                                tr!("panels.build_output.debug_warn_compressed")
                            }
                            Some(_) => tr!("panels.build_output.debug_warn_missing"),
                        };
                        tr!(
                            "panels.build_output.artifact_snapshot_sha",
                            sha = &a.elf_sha256[..12],
                            debug_warn = debug_warn
                        )
                    })
                    .unwrap_or_default();
                let dirty_warn = if last.source_modified_during_build {
                    tr!("panels.build_output.dirty_source_warn")
                } else {
                    ""
                };
                let target = last
                    .target_name
                    .as_deref()
                    .unwrap_or_else(|| tr!("panels.build_output.default_target"));
                let configure_note = if last.configured_this_run {
                    tr!("panels.build_output.configure_included")
                } else {
                    tr!("panels.build_output.configure_skipped")
                };
                let banner_msg = if with_warnings {
                    tr!(
                        "panels.build_output.summary_succeeded_warnings",
                        action = last.action.label(),
                        preset = last.preset_name,
                        target = target,
                        duration_ms = last.duration_ms,
                        configure_note = configure_note,
                        elf_text = elf_text,
                        artifact_text = artifact_text,
                        dirty_warn = dirty_warn
                    )
                } else {
                    tr!(
                        "panels.build_output.summary_succeeded",
                        action = last.action.label(),
                        preset = last.preset_name,
                        target = target,
                        duration_ms = last.duration_ms,
                        configure_note = configure_note,
                        elf_text = elf_text,
                        artifact_text = artifact_text,
                        dirty_warn = dirty_warn
                    )
                };
                summary_line = Some((if with_warnings { warn_bg } else { success_bg }, banner_msg));
            }
            BuildStatus::Failed { kind, headline } => {
                let preserved = bp
                    .last_successful_build
                    .as_ref()
                    .map(|ok| match (&ok.artifact, &ok.verified_elf) {
                        (Some(a), _) => tr!(
                            "panels.build_output.preserved_snapshot",
                            sha = &a.elf_sha256[..12],
                            path = a.snapshot_elf_path.display()
                        ),
                        (None, Some(e)) => {
                            tr!("panels.build_output.preserved_elf", path = e.path.display())
                        }
                        (None, None) => String::new(),
                    })
                    .unwrap_or_default();
                summary_line = Some((
                    danger_bg,
                    format!("[{}] {headline}{preserved}", kind.label()),
                ));
            }
            BuildStatus::Cancelled { stage } => {
                summary_line = Some((
                    warn_bg,
                    tr!(
                        "panels.build_output.summary_cancelled",
                        stage = stage.label(),
                        duration_ms = last.duration_ms
                    ),
                ));
            }
            BuildStatus::TimedOut { stage } => {
                summary_line = Some((
                    danger_bg,
                    tr!(
                        "panels.build_output.summary_timed_out",
                        stage = stage.label(),
                        duration_ms = last.duration_ms
                    ),
                ));
            }
            _ => {}
        }
    }

    let gap_note = if bp.log_buffer.has_gaps() {
        Some(tr!(
            "panels.build_output.log_gap_warning",
            dropped_lines = bp.log_buffer.dropped_lines(),
            dropped_bytes = bp.log_buffer.dropped_bytes(),
            dropped_chunks = bp.log_buffer.channel_dropped_chunks()
        ))
    } else {
        None
    };

    if summary_line.is_none() && gap_note.is_none() {
        return None;
    }

    let (bg, main_text) = summary_line.unwrap_or((warn_bg, String::new()));
    let diag_count = bp.diagnostics.collection.len();
    let show_diag_shortcut =
        diag_count > 0 || bp.diagnostics.collection.has_unrecognized_failure_output;
    Some(
        v_flex()
            .w_full()
            .px_2()
            .py(px(3.))
            .gap(px(2.))
            .bg(bg)
            .border_b_1()
            .border_color(border_color)
            .when(!main_text.is_empty(), |el| {
                el.child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .justify_between()
                        .items_center()
                        .child(div().text_xs().child(main_text))
                        .when(show_diag_shortcut, |row| {
                            row.child(
                                Button::new("btn-build-banner-open-diagnostics")
                                    .ghost()
                                    .xsmall()
                                    .label(if diag_count > 0 {
                                        tr!(
                                            "panels.build_output.btn_locate_diagnostics",
                                            count = diag_count
                                        )
                                    } else {
                                        tr!("panels.build_output.btn_open_diagnostics").to_string()
                                    })
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.open_results_tab(ResultsTab::Problems, cx);
                                    })),
                            )
                        }),
                )
            })
            .when_some(gap_note, |el, note| {
                el.child(div().text_xs().text_color(muted_fg).child(note))
            })
            .into_any_element(),
    )
}

#[inline(never)]
fn render_firmware_memory_strip(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    let bp = &wb.build_panel;
    let active = wb.active_memory_artifact();
    let overflows = wb.active_linker_overflows();
    if active.is_none() && overflows.is_empty() {
        return None;
    }

    let theme = cx.theme();
    let border = theme.border;
    let card_bg = theme.background;
    let link_color = theme.link;
    let success_color = theme.success;
    let ws_root = wb.workspace_root_path();

    let mut container = v_flex()
        .id("pinara-firmware-memory-strip")
        .w_full()
        .px_2p5()
        .py(px(4.))
        .gap(px(4.))
        .bg(card_bg)
        .border_b_1()
        .border_color(border);

    if !overflows.is_empty() {
        container = container.child(render_linker_overflow_rows(overflows, cx));
    }

    if let Some((artifact, is_preserved)) = active
        && let Some(mem) = &artifact.memory_usage
    {
        let flash_delta = mem.delta.as_ref().map(|d| d.flash_delta_bytes);
        let ram_delta = mem.delta.as_ref().map(|d| d.ram_delta_bytes);

        let flash_el = render_memory_meter(
            "Flash",
            mem.flash_used_bytes,
            mem.flash_capacity_bytes,
            mem.flash_percent(),
            mem.flash_overflow_bytes,
            mem.flash_alert(),
            flash_delta,
            link_color,
            cx,
        );

        let ram_el = if mem.has_discrete_ram_regions {
            render_discrete_ram_meter(mem, ram_delta, cx)
        } else {
            render_memory_meter(
                "RAM",
                mem.ram_used_bytes,
                mem.ram_capacity_bytes,
                mem.ram_percent(),
                mem.ram_overflow_bytes,
                mem.ram_alert(),
                ram_delta,
                success_color,
                cx,
            )
        };

        let mut badges = h_flex().gap_1().flex_wrap().items_center();
        if is_preserved {
            badges = badges.child(
                ui::Tag::warning()
                    .xsmall()
                    .child(tr!("panels.build_output.mem_tag_preserved")),
            );
        }
        if let Some(dwarf_label) = artifact.debug_info.dwarf_badge_label() {
            let tag = if artifact.supports_full_source_debug() {
                ui::Tag::info().xsmall().child(dwarf_label)
            } else {
                ui::Tag::warning().xsmall().child(format!(
                    "{dwarf_label} · {}",
                    tr!("panels.build_output.mem_tag_no_line_short")
                ))
            };
            badges = badges.child(tag);
        } else if !artifact.supports_full_source_debug() {
            badges = badges.child(
                ui::Tag::warning()
                    .xsmall()
                    .child(tr!("panels.build_output.mem_tag_no_dwarf_short")),
            );
        }
        if let Some(bound) = &artifact.program_image {
            badges = badges.child(ui::Tag::secondary().xsmall().child(tr!(
                "panels.build_output.mem_tag_bound_image",
                format = bound.format.short_label(),
                size = format_memory_bytes(bound.image_byte_len)
            )));
        }
        if mem.static_stack_heap_bytes > 0 {
            badges = badges.child(ui::Tag::secondary().xsmall().child(tr!(
                "panels.build_output.mem_note_static_stack_heap",
                size = format_memory_bytes(mem.static_stack_heap_bytes)
            )));
        }
        if mem.has_external_flash_regions {
            badges = badges.child(
                ui::Tag::info()
                    .xsmall()
                    .child(tr!("panels.build_output.mem_note_ext_flash")),
            );
        }
        if mem.has_unmapped_regions {
            badges = badges.child(
                ui::Tag::warning()
                    .xsmall()
                    .child(tr!("panels.build_output.mem_note_unmapped")),
            );
        }
        if mem.has_flash_lma_overlap {
            badges = badges.child(
                ui::Tag::danger()
                    .xsmall()
                    .child(tr!("panels.build_output.mem_note_flash_overlap")),
            );
        }
        if mem.has_ram_vma_overlap {
            badges = badges.child(
                ui::Tag::info()
                    .xsmall()
                    .child(tr!("panels.build_output.mem_note_ram_overlay")),
            );
        }

        let sym_count = mem.top_symbols.len();
        let sec_count = mem.sections.len();
        let expanded = bp.memory_details_expanded;
        let toggle_icon = if expanded {
            PinaraIcon::ChevronDown.sized(13.)
        } else {
            PinaraIcon::ChevronRight.sized(13.)
        };
        let toggle_btn = Button::new("btn-toggle-memory-details")
            .ghost()
            .xsmall()
            .compact()
            .icon(toggle_icon)
            .label(tr!(
                "panels.build_output.btn_memory_details",
                symbols = sym_count,
                sections = sec_count
            ))
            .on_click(cx.listener(|this, _, _window, cx| {
                this.toggle_build_memory_details(cx);
            }));

        container = container.child(
            h_flex()
                .w_full()
                .gap_2()
                .flex_wrap()
                .items_center()
                .child(flash_el)
                .child(ram_el)
                .child(badges)
                .child(div().flex_1())
                .child(toggle_btn),
        );

        if let Some(ps) = &mem.armlink_program_size {
            container = container.child(render_armlink_program_size_row(ps, cx));
        }

        if expanded {
            container = container.child(render_memory_details_drawer(bp, mem, ws_root, cx));
        }
    }

    Some(container.into_any_element())
}

#[inline(never)]
fn render_linker_overflow_rows(
    overflows: &[LinkerOverflowReport],
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let danger = theme.danger;
    let mono = theme.mono_font_family.clone();

    v_flex()
        .w_full()
        .px_2()
        .py(px(3.))
        .gap(px(2.))
        .rounded(px(6.))
        .bg(danger.opacity(0.10))
        .border_1()
        .border_color(danger.opacity(0.26))
        .children(overflows.iter().map(|ov| {
            let region = ov
                .region
                .as_deref()
                .unwrap_or_else(|| tr!("panels.build_output.mem_unknown_region"));
            let detail = match (&ov.section, ov.overflow_bytes) {
                (Some(sec), Some(bytes)) => tr!(
                    "panels.build_output.mem_linker_overflow_region_sec_bytes",
                    region = region,
                    section = sec,
                    bytes = format!("{} ({bytes} B)", format_memory_bytes(bytes))
                ),
                (None, Some(bytes)) => tr!(
                    "panels.build_output.mem_linker_overflow_region_bytes",
                    region = region,
                    bytes = format!("{} ({bytes} B)", format_memory_bytes(bytes))
                ),
                (Some(sec), None) => tr!(
                    "panels.build_output.mem_linker_overflow_region_sec",
                    region = region,
                    section = sec
                ),
                (None, None) => ov.raw_line.clone(),
            };
            h_flex()
                .gap_1p5()
                .items_center()
                .child(
                    ui::Tag::danger()
                        .xsmall()
                        .child(tr!("panels.build_output.mem_tag_overflow")),
                )
                .child(
                    div()
                        .font_family(mono.clone())
                        .text_size(px(11.5))
                        .text_color(danger)
                        .child(detail),
                )
                .into_any_element()
        }))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn render_memory_meter(
    label: &'static str,
    used_bytes: u64,
    capacity_bytes: Option<u64>,
    percent: Option<f64>,
    overflow_bytes: Option<u64>,
    alert: MemoryAlertLevel,
    delta_bytes: Option<i64>,
    normal_bar_color: gpui_kit::Hsla,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let mono = theme.mono_font_family.clone();
    let bar_color = match alert {
        MemoryAlertLevel::Normal => normal_bar_color,
        MemoryAlertLevel::Warning => theme.warning,
        MemoryAlertLevel::Overflow => theme.danger,
    };

    let mut row = h_flex().gap_1p5().items_center();
    row = row.child(
        div()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.foreground)
            .child(format!("{label}:")),
    );

    if let Some(cap) = capacity_bytes.filter(|&c| c > 0) {
        let ratio = if alert == MemoryAlertLevel::Overflow {
            1.0f32
        } else {
            (used_bytes as f64 / cap as f64).clamp(0.0, 1.0) as f32
        };
        let summary_text = match percent {
            Some(pct) => format!(
                "{} / {} ({pct:.1}%)",
                format_memory_bytes(used_bytes),
                format_memory_bytes(cap)
            ),
            None => format!(
                "{} / {}",
                format_memory_bytes(used_bytes),
                format_memory_bytes(cap)
            ),
        };
        row = row
            .child(
                div()
                    .w(px(76.))
                    .h(px(6.))
                    .rounded_full()
                    .overflow_hidden()
                    .bg(theme.border.opacity(0.55))
                    .child(
                        div()
                            .h_full()
                            .w(relative(ratio))
                            .rounded_full()
                            .bg(bar_color),
                    ),
            )
            .child(
                div()
                    .font_family(mono)
                    .text_size(px(11.5))
                    .text_color(match alert {
                        MemoryAlertLevel::Overflow => theme.danger,
                        MemoryAlertLevel::Warning => theme.warning,
                        MemoryAlertLevel::Normal => theme.foreground,
                    })
                    .child(summary_text),
            );

        if let Some(ov) = overflow_bytes.filter(|&b| b > 0) {
            row = row.child(ui::Tag::danger().xsmall().child(tr!(
                "panels.build_output.mem_overflow_plus",
                bytes = format_memory_bytes(ov)
            )));
        } else if alert == MemoryAlertLevel::Warning {
            row = row.child(
                ui::Tag::warning()
                    .xsmall()
                    .child(tr!("panels.build_output.mem_tag_high_usage")),
            );
        }
    } else {
        // Capacity unknown: show exact bytes honestly, never fabricate a percentage bar.
        let exact_text = if used_bytes < 1024 {
            format!("{used_bytes} B")
        } else {
            format!("{} ({used_bytes} B)", format_memory_bytes(used_bytes))
        };
        row = row
            .child(
                div()
                    .font_family(mono)
                    .text_size(px(11.5))
                    .text_color(theme.foreground)
                    .child(exact_text),
            )
            .child(
                ui::Tag::secondary()
                    .xsmall()
                    .child(tr!("panels.build_output.mem_capacity_unknown")),
            );
    }

    if let Some(delta) = delta_bytes {
        row = row.child(render_delta_tag(delta));
    }

    row.into_any_element()
}

#[inline(never)]
fn render_discrete_ram_meter(
    mem: &FirmwareMemoryUsage,
    delta_bytes: Option<i64>,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let mono = theme.mono_font_family.clone();
    let mut row = h_flex().gap_1p5().flex_wrap().items_center().child(
        div()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.foreground)
            .child(format!(
                "RAM ({}):",
                format_memory_bytes(mem.ram_used_bytes)
            )),
    );

    for reg in mem.discrete_ram_regions() {
        row = row.child(render_discrete_region_pill(reg, &mono, cx));
    }
    if let Some(delta) = delta_bytes {
        row = row.child(render_delta_tag(delta));
    }
    row.into_any_element()
}

#[inline(never)]
fn render_discrete_region_pill(
    reg: &RegionMemoryUsage,
    mono: &SharedString,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let text = match reg.capacity_bytes.filter(|&c| c > 0) {
        Some(cap) => {
            let mut s = match reg.usage_percent() {
                Some(pct) => format!(
                    "{}: {} / {} ({pct:.1}%)",
                    reg.name,
                    format_memory_bytes(reg.used_bytes),
                    format_memory_bytes(cap)
                ),
                None => format!(
                    "{}: {} / {}",
                    reg.name,
                    format_memory_bytes(reg.used_bytes),
                    format_memory_bytes(cap)
                ),
            };
            if let Some(ov) = reg.overflow_bytes.filter(|&b| b > 0) {
                s.push_str(&format!(" (+{})", format_memory_bytes(ov)));
            }
            s
        }
        None => format!("{}: {}", reg.name, format_memory_bytes(reg.used_bytes)),
    };
    let tag = match reg.alert_level() {
        MemoryAlertLevel::Overflow => ui::Tag::danger(),
        MemoryAlertLevel::Warning => ui::Tag::warning(),
        MemoryAlertLevel::Normal => ui::Tag::secondary(),
    };
    let _ = cx;
    tag.xsmall()
        .font_family(mono.clone())
        .child(text)
        .into_any_element()
}

fn render_delta_tag(delta: i64) -> ui::Tag {
    let label = format!("Δ {}", format_memory_delta(delta));
    if delta > 0 {
        ui::Tag::warning().xsmall().child(label)
    } else if delta < 0 {
        ui::Tag::success().xsmall().child(label)
    } else {
        ui::Tag::secondary().xsmall().child(label)
    }
}

#[inline(never)]
fn render_armlink_program_size_row(
    ps: &pinara_core::ArmlinkProgramSize,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let mono = theme.mono_font_family.clone();
    div()
        .font_family(mono)
        .text_size(px(11.))
        .text_color(theme.muted_foreground)
        .child(tr!(
            "panels.build_output.mem_armlink_program_size",
            code = ps.code,
            ro = ps.ro_data,
            rw = ps.rw_data,
            zi = ps.zi_data,
            flash = format_memory_bytes(ps.approx_flash_bytes()),
            ram = format_memory_bytes(ps.ram_bytes())
        ))
        .into_any_element()
}

#[inline(never)]
fn render_memory_details_drawer(
    bp: &BuildPanelState,
    mem: &FirmwareMemoryUsage,
    workspace_root: Option<&std::path::Path>,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let border = theme.border;
    let muted_fg = theme.muted_foreground;
    let drawer_bg = theme.sidebar.opacity(0.35);
    let active_tab = bp.memory_details_tab;
    let scroll_handle = bp.memory_details_scroll_handle.clone();

    let tab_bar = h_flex()
        .w_full()
        .px_2()
        .py(px(2.))
        .gap_1()
        .items_center()
        .justify_between()
        .border_b_1()
        .border_color(border.opacity(0.75))
        .child(
            h_flex()
                .gap_1()
                .items_center()
                .child(ui::panel_tab(
                    Button::new("btn-memory-tab-symbols")
                        .ghost()
                        .xsmall()
                        .compact()
                        .label(tr!(
                            "panels.build_output.mem_tab_top_symbols",
                            count = mem.top_symbols.len()
                        ))
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.set_build_memory_details_tab(MemoryDetailsTab::TopSymbols, cx);
                        })),
                    active_tab == MemoryDetailsTab::TopSymbols,
                    cx,
                ))
                .child(ui::panel_tab(
                    Button::new("btn-memory-tab-sections")
                        .ghost()
                        .xsmall()
                        .compact()
                        .label(tr!(
                            "panels.build_output.mem_tab_sections",
                            count = mem.sections.len()
                        ))
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.set_build_memory_details_tab(MemoryDetailsTab::Sections, cx);
                        })),
                    active_tab == MemoryDetailsTab::Sections,
                    cx,
                )),
        )
        .child(div().text_size(px(11.)).text_color(muted_fg).child(
            if active_tab == MemoryDetailsTab::TopSymbols {
                tr!("panels.build_output.mem_symbols_click_hint")
            } else {
                tr!("panels.build_output.mem_sections_lma_vma_hint")
            },
        ));

    let body_rows: Vec<AnyElement> = match active_tab {
        MemoryDetailsTab::TopSymbols => {
            if mem.top_symbols.is_empty() {
                vec![
                    div()
                        .px_2p5()
                        .py_2()
                        .text_xs()
                        .text_color(muted_fg)
                        .child(tr!("panels.build_output.mem_empty_symbols"))
                        .into_any_element(),
                ]
            } else {
                mem.top_symbols
                    .iter()
                    .enumerate()
                    .map(|(idx, sym)| render_top_symbol_row(idx, sym, workspace_root, cx))
                    .collect()
            }
        }
        MemoryDetailsTab::Sections => {
            if mem.sections.is_empty() {
                vec![
                    div()
                        .px_2p5()
                        .py_2()
                        .text_xs()
                        .text_color(muted_fg)
                        .child(tr!("panels.build_output.mem_empty_sections"))
                        .into_any_element(),
                ]
            } else {
                mem.sections
                    .iter()
                    .enumerate()
                    .map(|(idx, sec)| render_section_usage_row(idx, sec, cx))
                    .collect()
            }
        }
    };

    v_flex()
        .w_full()
        .rounded(px(6.))
        .border_1()
        .border_color(border.opacity(0.85))
        .bg(drawer_bg)
        .overflow_hidden()
        .child(tab_bar)
        .child(
            div()
                .relative()
                .w_full()
                .max_h(px(116.))
                .child(
                    v_flex()
                        .id("build-memory-details-scroll")
                        .w_full()
                        .max_h(px(116.))
                        .overflow_y_scroll()
                        .track_scroll(&scroll_handle)
                        .px_1()
                        .py(px(2.))
                        .gap(px(1.))
                        .children(body_rows),
                )
                .vertical_scrollbar(&scroll_handle),
        )
        .into_any_element()
}

#[inline(never)]
fn render_top_symbol_row(
    idx: usize,
    sym: &ElfSymbolUsage,
    workspace_root: Option<&std::path::Path>,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let mono = theme.mono_font_family.clone();
    let muted_fg = theme.muted_foreground;
    let fg = theme.foreground;
    let link_color = theme.link;

    let kind_tag = match sym.kind {
        ElfSymbolKind::Function => ui::Tag::info().xsmall().child("FN"),
        ElfSymbolKind::Object => ui::Tag::secondary().xsmall().child("OBJ"),
    };

    let footprint = match (sym.flash_bytes > 0, sym.ram_bytes > 0) {
        (true, true) => format!(
            "Flash {} · RAM {}",
            format_memory_bytes(sym.flash_bytes),
            format_memory_bytes(sym.ram_bytes)
        ),
        (true, false) => format!("Flash {}", format_memory_bytes(sym.flash_bytes)),
        (false, true) => format!("RAM {}", format_memory_bytes(sym.ram_bytes)),
        (false, false) => format_memory_bytes(sym.size_bytes),
    };

    let loc_label = sym
        .source
        .as_ref()
        .map(|src| {
            let rel = format_display_path(&src.file, workspace_root);
            match src.line {
                Some(line) => format!("{rel}:{line}"),
                None => rel,
            }
        })
        .unwrap_or_else(|| "—".to_string());

    let a11y_label = SharedString::from(format!("{} {footprint} {loc_label}", sym.name));
    let sym_for_click = sym.clone();

    let row_inner = h_flex()
        .w_full()
        .gap_2()
        .items_center()
        .child(
            div()
                .w(px(24.))
                .flex_shrink_0()
                .font_family(mono.clone())
                .text_size(px(11.))
                .text_color(muted_fg)
                .child(format!("#{}", idx + 1)),
        )
        .child(kind_tag)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(mono.clone())
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg)
                .child(sym.name.clone()),
        )
        .child(
            div()
                .w(px(88.))
                .flex_shrink_0()
                .truncate()
                .font_family(mono.clone())
                .text_size(px(11.))
                .text_color(muted_fg)
                .child(sym.section_name.clone()),
        )
        .child(
            div()
                .w(px(136.))
                .flex_shrink_0()
                .font_family(mono.clone())
                .text_size(px(11.))
                .text_color(fg)
                .child(footprint),
        )
        .child(
            div()
                .w(px(164.))
                .flex_shrink_0()
                .truncate()
                .font_family(mono)
                .text_size(px(11.))
                .text_color(link_color)
                .child(loc_label),
        );

    ListItem::new(SharedString::from(format!("btn-top-symbol-row-{idx}")))
        .w_full()
        .px_2()
        .py(px(2.5))
        .rounded(px(4.))
        .accessibility_label(a11y_label)
        .on_click(cx.listener(move |this, _, window, cx| {
            this.navigate_to_firmware_symbol(sym_for_click.clone(), window, cx);
        }))
        .child(row_inner)
        .into_any_element()
}

#[inline(never)]
fn render_section_usage_row(
    idx: usize,
    sec: &ElfSectionUsage,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let mono = theme.mono_font_family.clone();
    let muted_fg = theme.muted_foreground;
    let fg = theme.foreground;

    let res_tag = match sec.residency {
        SectionResidencyKind::FlashOnly => ui::Tag::info().xsmall().child("Flash"),
        SectionResidencyKind::FlashAndRam => ui::Tag::warning().xsmall().child("Flash+RAM"),
        SectionResidencyKind::RamOnly => ui::Tag::success().xsmall().child("RAM"),
        SectionResidencyKind::ExternalFlash => ui::Tag::secondary().xsmall().child("Ext Flash"),
        SectionResidencyKind::Other => ui::Tag::secondary().xsmall().child("Other"),
    };

    let lma_str = sec
        .lma
        .map(|a| format!("LMA 0x{a:08X}"))
        .unwrap_or_else(|| "LMA —".to_string());
    let vma_str = format!("VMA 0x{:08X}", sec.vma);

    h_flex()
        .id(("row-memory-section", idx))
        .w_full()
        .px_2()
        .py(px(2.))
        .gap_2()
        .items_center()
        .child(
            div()
                .w(px(140.))
                .flex_shrink_0()
                .truncate()
                .font_family(mono.clone())
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg)
                .child(sec.name.clone()),
        )
        .child(res_tag)
        .child(
            div()
                .w(px(110.))
                .flex_shrink_0()
                .font_family(mono.clone())
                .text_size(px(11.))
                .text_color(muted_fg)
                .child(lma_str),
        )
        .child(
            div()
                .w(px(110.))
                .flex_shrink_0()
                .font_family(mono.clone())
                .text_size(px(11.))
                .text_color(muted_fg)
                .child(vma_str),
        )
        .child(
            div()
                .flex_1()
                .font_family(mono)
                .text_size(px(11.))
                .text_color(fg)
                .child(format!(
                    "Flash {} · RAM {}",
                    format_memory_bytes(sec.flash_bytes),
                    format_memory_bytes(sec.ram_bytes)
                )),
        )
        .when(sec.is_static_stack_or_heap, |row| {
            row.child(
                ui::Tag::secondary()
                    .xsmall()
                    .child(tr!("panels.build_output.mem_section_stack_heap_badge")),
            )
        })
        .into_any_element()
}

enum OutputRow<'a> {
    Build(&'a pinara_core::BuildLogEntry, LogSeverity),
    Background(ParsedLogLine<'a>),
}

fn recent_output_rows<'a>(
    bp: &'a BuildPanelState,
    output_lines: &'a BackgroundLogBuffer,
) -> Vec<(u64, OutputRow<'a>)> {
    // One extra matching row tells the viewport when to show its truncation notice.
    let limit = MAX_RENDERED_OUTPUT_LINES + 1;
    let build_row = |(entry, severity): (&'a pinara_core::BuildLogEntry, LogSeverity)| {
        (entry.timestamp_ms, OutputRow::Build(entry, severity))
    };
    let background_row =
        |entry: &'a BackgroundLogEntry| (entry.row.0, OutputRow::Background(entry.parsed()));
    let mut rows = Vec::with_capacity(limit * 2);
    if bp.errors_only_filter {
        rows.extend(
            bp.log_buffer
                .classified_alert_entries()
                .rev()
                .take(limit)
                .map(build_row),
        );
        rows.extend(
            output_lines
                .alert_entries()
                .rev()
                .take(limit)
                .map(background_row),
        );
    } else {
        rows.extend(
            bp.log_buffer
                .classified_entries()
                .rev()
                .take(limit)
                .map(build_row),
        );
        rows.extend(
            output_lines
                .entries
                .iter()
                .rev()
                .take(limit)
                .map(background_row),
        );
    }
    rows.sort_by_key(|(timestamp, _)| Reverse(*timestamp));
    rows.truncate(limit);
    rows.reverse();
    rows
}

#[inline(never)]
fn render_output_lines(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let bp = &wb.build_panel;
    let theme = cx.theme();
    let mono_font = theme.mono_font_family.clone();
    let muted_fg = theme.muted_foreground;
    let palette = LogPalette::from_theme(theme);

    let visible_rows = recent_output_rows(bp, &wb.output_lines);
    let hidden_prefix = visible_rows.len().saturating_sub(MAX_RENDERED_OUTPUT_LINES);
    let is_empty = visible_rows.is_empty();
    let scroll_handle = bp.log_scroll_handle.clone();

    div()
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .bg(palette.surface_bg)
        .child(
            v_flex()
                .id("build-output-log-scroll")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&scroll_handle)
                .px_1p5()
                .py_1()
                .gap(px(0.))
                .when(hidden_prefix > 0, |el| {
                    el.child(
                        div()
                            .px_1p5()
                            .py(px(1.))
                            .font_family(mono_font.clone())
                            .font_weight(FontWeight::NORMAL)
                            .text_size(px(11.))
                            .text_color(muted_fg)
                            .child(tr!(
                                "panels.build_output.truncated_lines",
                                max = MAX_RENDERED_OUTPUT_LINES
                            )),
                    )
                })
                .when(is_empty, |el| {
                    el.child(
                        div()
                            .px_2()
                            .py_1()
                            .font_family(mono_font.clone())
                            .font_weight(FontWeight::NORMAL)
                            .text_size(px(11.5))
                            .text_color(muted_fg)
                            .child(if bp.errors_only_filter {
                                tr!("panels.build_output.empty_filtered")
                            } else {
                                tr!("panels.build_output.empty_all")
                            }),
                    )
                })
                .children(visible_rows.into_iter().skip(hidden_prefix).map(
                    move |(_, row)| match row {
                        OutputRow::Background(parsed) => {
                            render_background_log_row(parsed, &mono_font, palette)
                        }
                        OutputRow::Build(entry, severity) => {
                            render_build_log_row(entry, severity, &mono_font, palette)
                        }
                    },
                )),
        )
        .vertical_scrollbar(&scroll_handle)
        .into_any_element()
}

#[inline(never)]
fn render_build_log_row(
    entry: &pinara_core::BuildLogEntry,
    severity: LogSeverity,
    mono_font: &SharedString,
    palette: LogPalette,
) -> AnyElement {
    let stream = entry.stream;
    let is_stderr = stream == BuildLogStream::Stderr;
    let is_system = stream == BuildLogStream::System;
    let stage_tag = entry.stage.short_tag();
    let stream_tag = match stream {
        BuildLogStream::Stdout => "out",
        BuildLogStream::Stderr => "err",
        BuildLogStream::System => "sys",
    };
    let tag_color = palette.build_tag_color(stage_tag, severity, is_system);
    let base_color = if is_stderr && severity == LogSeverity::Error {
        palette.danger.opacity(0.92)
    } else {
        palette.fg
    };

    let text = SharedString::from(entry.text.clone());
    let highlights = compute_build_body_highlights(text.as_ref(), &palette);
    let body_el = if highlights.is_empty() {
        div().child(text).into_any_element()
    } else {
        StyledText::new(text)
            .with_highlights(highlights)
            .into_any_element()
    };

    let tag_label = SharedString::from(format!("{stage_tag}:{stream_tag}"));
    render_terminal_log_row(
        Some(tag_label),
        tag_color,
        severity,
        is_system,
        base_color,
        body_el,
        mono_font,
        palette,
    )
}

#[inline(never)]
fn render_background_log_row(
    parsed: ParsedLogLine<'_>,
    mono_font: &SharedString,
    palette: LogPalette,
) -> AnyElement {
    let tag_color = palette.tag_color(parsed.category, parsed.severity);
    let body_text = SharedString::from(parsed.body.to_string());
    let highlights = compute_background_body_highlights(body_text.as_ref(), &palette);
    let body_el = if highlights.is_empty() {
        div().child(body_text).into_any_element()
    } else {
        StyledText::new(body_text)
            .with_highlights(highlights)
            .into_any_element()
    };

    let tag_label = parsed.tag.map(|t| SharedString::from(t.to_string()));
    render_terminal_log_row(
        tag_label,
        tag_color,
        parsed.severity,
        false,
        palette.fg,
        body_el,
        mono_font,
        palette,
    )
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(crate) fn render_terminal_log_row(
    tag: Option<SharedString>,
    tag_color: gpui_kit::Hsla,
    severity: LogSeverity,
    is_system_hint: bool,
    base_color: gpui_kit::Hsla,
    body_el: AnyElement,
    mono_font: &SharedString,
    palette: LogPalette,
) -> AnyElement {
    let row_tint = palette.row_tint(severity);
    let (glyph, glyph_color) = match severity {
        LogSeverity::Error => ("×", palette.danger),
        LogSeverity::Warning => ("!", palette.warning),
        LogSeverity::Success => ("✓", palette.success),
        LogSeverity::Normal if tag.is_none() => (" ", palette.muted),
        LogSeverity::Normal if is_system_hint => ("›", tag_color.opacity(0.75)),
        LogSeverity::Normal => ("·", tag_color.opacity(0.60)),
    };

    let tag_slot = match tag {
        Some(label) => div()
            .h(px(16.))
            .min_w(px(64.))
            .mt(px(0.5))
            .px(px(6.5))
            .rounded_full()
            .bg(palette.badge_bg(tag_color))
            .border_1()
            .border_color(tag_color.opacity(0.18))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .font_family(mono_font.clone())
            .text_size(px(10.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(tag_color)
            .child(label)
            .into_any_element(),
        None => div()
            .w(px(64.))
            .h(px(16.))
            .flex_shrink_0()
            .into_any_element(),
    };

    let hover_bg = palette.hover_bg;
    h_flex()
        .w_full()
        .items_start()
        .gap(px(5.))
        .px_1p5()
        .py(px(1.))
        .rounded(px(3.))
        .when_some(row_tint, |d, bg| d.bg(bg))
        .hover(move |s| s.bg(hover_bg))
        .child(
            div()
                .w(px(10.))
                .h(px(16.))
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .font_family(mono_font.clone())
                .text_size(px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(glyph_color)
                .child(glyph),
        )
        .child(tag_slot)
        .child(
            div()
                .h(px(16.))
                .flex()
                .flex_shrink_0()
                .items_center()
                .font_family(mono_font.clone())
                .text_size(px(11.))
                .text_color(palette.separator)
                .child("│"),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(11.5))
                .line_height(px(16.))
                .font_family(mono_font.clone())
                .font_weight(FontWeight::NORMAL)
                .text_color(base_color)
                .child(body_el),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_rows_reuse_cached_build_and_background_classification() {
        let mut bp = BuildPanelState::new();
        let mut background = BackgroundLogBuffer::with_capacity(4);
        for (time, line) in [
            (1, "[警告] 中文消息"),
            (3, "[] plain"),
            (5, "[Git]"),
            (7, "ordinary"),
        ] {
            background.push_back((time, line.to_string()));
        }
        bp.log_buffer
            .push_system(BuildStage::Build, "0 Error(s), 0 Warning(s).", 2);
        bp.log_buffer
            .push_system(BuildStage::Build, "error.c:3: error: missing expression", 4);
        for (_, row) in recent_output_rows(&bp, &background) {
            match row {
                OutputRow::Build(entry, severity) => assert_eq!(
                    severity,
                    pinara_core::build::classify_build_line_severity(&entry.text, false)
                ),
                OutputRow::Background(parsed) => {
                    let entry = background
                        .entries
                        .iter()
                        .find(|entry| entry.parsed() == parsed)
                        .unwrap();
                    assert_eq!(parsed, parse_background_log_line(&entry.row.1));
                }
            }
        }
        background.pop_front();
        bp.errors_only_filter = true;
        let rows = recent_output_rows(&bp, &background);
        assert_eq!(rows.iter().map(|row| row.0).collect::<Vec<_>>(), [4]);
        background.clear();
        background.push_back((8, "[警告]新消息".to_string()));
        assert_eq!(
            background.entries[0].parsed(),
            parse_background_log_line("[警告]新消息")
        );
    }

    #[test]
    fn background_alert_index_survives_eviction_and_clear() {
        let mut log = BackgroundLogBuffer::with_capacity(4);
        for (timestamp, text) in [
            (1, "[错误] failed"),
            (2, "ordinary"),
            (3, "警告"),
            (4, "[Git] done"),
        ] {
            log.push_back((timestamp, text.to_string()));
        }
        assert_eq!(
            log.alert_entries()
                .map(|entry| entry.row.0)
                .collect::<Vec<_>>(),
            [1, 3]
        );
        log.pop_front();
        log.pop_front();
        assert_eq!(
            log.alert_entries()
                .map(|entry| entry.row.0)
                .collect::<Vec<_>>(),
            [3]
        );
        log.clear();
        assert_eq!(log.alert_entries().count(), 0);
        log.push_back((5, "[警告] resumed".to_string()));
        assert_eq!(log.alert_entries().next().unwrap().row.0, 5);
    }

    #[test]
    fn output_filter_uses_shared_build_severity_and_preserves_truncation() {
        let mut bp = BuildPanelState::new();
        let background = BackgroundLogBuffer::with_capacity(0);
        bp.errors_only_filter = true;
        for (timestamp, stream, text) in [
            (1, BuildLogStream::Stdout, "警告：未使用变量\n"),
            (2, BuildLogStream::Stdout, "multiple definition of main\n"),
            (3, BuildLogStream::Stderr, "main.c:1: note: declared here\n"),
            (4, BuildLogStream::Stdout, "bare warning\n"),
        ] {
            bp.log_buffer
                .push_chunk(BuildStage::Build, stream, text, timestamp);
        }
        assert_eq!(
            recent_output_rows(&bp, &background)
                .iter()
                .map(|row| row.0)
                .collect::<Vec<_>>(),
            [1, 2, 4]
        );
        for timestamp in 5..(MAX_RENDERED_OUTPUT_LINES as u64 + 10) {
            bp.log_buffer
                .push_system(BuildStage::Build, "warning", timestamp);
        }
        let rows = recent_output_rows(&bp, &background);
        assert_eq!(rows.len(), MAX_RENDERED_OUTPUT_LINES + 1);
        assert!(rows.windows(2).all(|pair| pair[0].0 <= pair[1].0));
        assert_eq!(rows.last().unwrap().0, MAX_RENDERED_OUTPUT_LINES as u64 + 9);
    }

    #[test]
    fn output_interleaves_build_process_and_git_and_filters_before_truncating() {
        let mut bp = BuildPanelState::new();
        let mut background = BackgroundLogBuffer::with_capacity(3);
        for entry in [
            (1, "[进程] 开始".to_string()),
            (3, "[Git] 提交完成".to_string()),
            (5, "[错误] git pull 失败".to_string()),
        ] {
            background.push_back(entry);
        }
        bp.log_buffer
            .push_system(BuildStage::Preflight, "检查工具", 2);
        bp.log_buffer.push_chunk(
            BuildStage::Preflight,
            BuildLogStream::Stderr,
            "compiler error\n",
            4,
        );
        let timestamps = |bp: &BuildPanelState| {
            recent_output_rows(bp, &background)
                .into_iter()
                .map(|(time, _)| time)
                .collect::<Vec<_>>()
        };
        assert_eq!(timestamps(&bp), [1, 2, 3, 4, 5]);
        for i in 0..=MAX_RENDERED_OUTPUT_LINES {
            bp.log_buffer
                .push_system(BuildStage::Preflight, "普通输出", 6 + i as u64);
        }
        assert_eq!(timestamps(&bp).len(), MAX_RENDERED_OUTPUT_LINES + 1);
        bp.errors_only_filter = true;
        assert_eq!(timestamps(&bp), [4, 5]);
    }
}
