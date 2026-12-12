use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use pinara_core::{
    BuildDiagnostic, ColumnUnit, DiagnosticCollection, DiagnosticPhase, DiagnosticSeverity,
    DiagnosticSource, FilePathKey, LspPosition, LspPositionEncoding, MemoryOverflowDetail,
    RelatedDiagnosticLocation, WorkspaceEpoch, format_display_path, tr,
};

use crate::app::PinaraWorkbench;
use crate::icons::PinaraIcon;
use crate::motion;
use crate::panels::build_output::ResultsTab;
use crate::ui::Tag;

/// Maximum diagnostics rendered simultaneously in the Problems scroll list.
const MAX_RENDERED_DIAGNOSTICS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiagnosticPhaseFilter {
    #[default]
    All,
    Configure,
    Compile,
    Link,
}

impl DiagnosticPhaseFilter {
    pub fn matches(self, phase: DiagnosticPhase) -> bool {
        match self {
            Self::All => true,
            Self::Configure => phase == DiagnosticPhase::Configure,
            Self::Compile => phase == DiagnosticPhase::Compile,
            Self::Link => phase == DiagnosticPhase::Link,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiagnosticSeverityFilter {
    #[default]
    All,
    ErrorsOnly,
    WarningsOnly,
    NotesOnly,
}

impl DiagnosticSeverityFilter {
    pub fn matches(self, severity: DiagnosticSeverity) -> bool {
        match self {
            Self::All => true,
            Self::ErrorsOnly => severity == DiagnosticSeverity::Error,
            Self::WarningsOnly => severity == DiagnosticSeverity::Warning,
            Self::NotesOnly => matches!(
                severity,
                DiagnosticSeverity::Note | DiagnosticSeverity::Info
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiagnosticSourceFilter {
    #[default]
    All,
    BuildOnly,
    ClangdOnly,
}

impl DiagnosticSourceFilter {
    pub fn matches(self, source: DiagnosticSource) -> bool {
        match self {
            Self::All => true,
            Self::BuildOnly => source != DiagnosticSource::Clangd,
            Self::ClangdOnly => source == DiagnosticSource::Clangd,
        }
    }
}

/// Deferred jump executed as soon as an asynchronously opened file finishes loading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDiagnosticNavigation {
    pub target_key: FilePathKey,
    pub target: JumpTarget,
    pub workspace_epoch: WorkspaceEpoch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JumpTarget {
    Location(u32, Option<u32>, ColumnUnit),
    Bookmark(u32),
    Definition(LspPosition, LspPositionEncoding),
}

/// State owned by `BuildPanelState` for B-04 build diagnostics and L-03 clangd live diagnostics,
/// keeping compiler/linker/CMake sources strictly distinct from clangd sources.
pub struct DiagnosticsPanelState {
    pub build_collection: DiagnosticCollection,
    pub lsp_by_uri: BTreeMap<String, Vec<BuildDiagnostic>>,
    pub next_lsp_diag_id: u64,
    pub collection: DiagnosticCollection,
    pub source_filter: DiagnosticSourceFilter,
    pub phase_filter: DiagnosticPhaseFilter,
    pub severity_filter: DiagnosticSeverityFilter,
    pub selected_id: Option<u64>,
    pub has_navigated_current_selection: bool,
    pub pending_navigation: Option<PendingDiagnosticNavigation>,
    pub scroll_handle: ScrollHandle,
}

impl Default for DiagnosticsPanelState {
    fn default() -> Self {
        Self::new()
    }
}

impl DiagnosticsPanelState {
    pub fn new() -> Self {
        Self {
            build_collection: DiagnosticCollection::default(),
            lsp_by_uri: BTreeMap::new(),
            next_lsp_diag_id: 1_000_000,
            collection: DiagnosticCollection::default(),
            source_filter: DiagnosticSourceFilter::All,
            phase_filter: DiagnosticPhaseFilter::All,
            severity_filter: DiagnosticSeverityFilter::All,
            selected_id: None,
            has_navigated_current_selection: false,
            pending_navigation: None,
            scroll_handle: ScrollHandle::new(),
        }
    }

    pub fn clear(&mut self) {
        self.build_collection = DiagnosticCollection::default();
        self.lsp_by_uri.clear();
        self.collection = DiagnosticCollection::default();
        self.selected_id = None;
        self.has_navigated_current_selection = false;
        self.pending_navigation = None;
    }

    /// Replaces build (CMake/GCC/LD/Ninja) diagnostics without discarding live clangd diagnostics.
    pub fn replace(&mut self, collection: DiagnosticCollection) {
        self.build_collection = collection;
        self.rebuild_combined_collection();
        self.selected_id = self.collection.items.first().map(|d| d.id);
        self.has_navigated_current_selection = false;
    }

    /// Replaces clangd diagnostics for a single URI (preserving build diagnostics & other URIs).
    pub fn replace_lsp_for_uri(&mut self, uri: String, items: Vec<BuildDiagnostic>) {
        if items.is_empty() {
            self.lsp_by_uri.remove(&uri);
        } else {
            self.lsp_by_uri.insert(uri, items);
        }
        self.rebuild_combined_collection();
    }

    /// Clears all clangd diagnostics (e.g. on workspace switch or language service stop),
    /// leaving build diagnostics intact.
    pub fn clear_lsp_diagnostics(&mut self) {
        if self.lsp_by_uri.is_empty() {
            return;
        }
        self.lsp_by_uri.clear();
        self.rebuild_combined_collection();
    }

    pub fn build_count(&self) -> usize {
        self.build_collection.len()
    }

    pub fn clangd_count(&self) -> usize {
        self.lsp_by_uri.values().map(Vec::len).sum()
    }

    fn rebuild_combined_collection(&mut self) {
        let mut items = Vec::with_capacity(self.build_collection.len() + self.clangd_count());
        items.extend(self.build_collection.items.iter().cloned());
        for diag_list in self.lsp_by_uri.values() {
            items.extend(diag_list.iter().cloned());
        }
        self.collection = DiagnosticCollection {
            items,
            has_unrecognized_failure_output: self.build_collection.has_unrecognized_failure_output,
        };
        if let Some(sel) = self.selected_id
            && !self.collection.items.iter().any(|d| d.id == sel)
        {
            self.selected_id = self.collection.items.first().map(|d| d.id);
            self.has_navigated_current_selection = false;
        }
    }

    pub fn filtered_items(&self) -> Vec<&BuildDiagnostic> {
        self.collection
            .items
            .iter()
            .filter(|d| {
                self.source_filter.matches(d.source)
                    && self.phase_filter.matches(d.phase)
                    && self.severity_filter.matches(d.severity)
            })
            .collect()
    }

    /// Returns the next or previous navigable diagnostic ID (preferring the active filter, falling back to all).
    pub fn next_navigable_id(&self, forward: bool) -> Option<u64> {
        let mut ids: Vec<u64> = self
            .filtered_items()
            .into_iter()
            .filter(|d| d.is_navigable())
            .map(|d| d.id)
            .collect();
        if ids.is_empty() {
            ids = self
                .collection
                .items
                .iter()
                .filter(|d| d.is_navigable())
                .map(|d| d.id)
                .collect();
        }
        if ids.is_empty() {
            return None;
        }
        let Some(current) = self.selected_id else {
            return if forward {
                ids.first().copied()
            } else {
                ids.last().copied()
            };
        };
        if !self.has_navigated_current_selection {
            if ids.contains(&current) {
                return Some(current);
            }
            return if forward {
                ids.first().copied()
            } else {
                ids.last().copied()
            };
        }
        match ids.iter().position(|&id| id == current) {
            Some(pos) => {
                let next_pos = if forward {
                    (pos + 1) % ids.len()
                } else if pos == 0 {
                    ids.len() - 1
                } else {
                    pos - 1
                };
                Some(ids[next_pos])
            }
            None => {
                if forward {
                    ids.first().copied()
                } else {
                    ids.last().copied()
                }
            }
        }
    }

    pub fn find_by_id(&self, id: u64) -> Option<&BuildDiagnostic> {
        self.collection.items.iter().find(|d| d.id == id)
    }

    pub fn status_bar_label(&self) -> String {
        let errs = self.collection.error_count();
        let warns = self.collection.warning_count();
        if self.collection.has_unrecognized_failure_output && errs == 0 {
            tr!("panels.diagnostics.status_unrecognized", warnings = warns)
        } else {
            format!("✗ {errs}  ⚠ {warns}")
        }
    }
}

/// Renders the bottom Problems / 编译诊断 panel body (B-04).
#[inline(never)]
pub fn render_diagnostics_body(
    wb: &PinaraWorkbench,
    window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let toolbar = render_diagnostics_toolbar(wb, cx);
    let unrecognized_banner = render_unrecognized_failure_banner(wb, cx);
    let list = render_diagnostics_list(wb, window, cx);

    v_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(toolbar)
        .children(unrecognized_banner)
        .child(list)
        .into_any_element()
}

#[inline(never)]
fn render_diagnostics_toolbar(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let ds = &wb.build_panel.diagnostics;
    let border_color = cx.theme().border;
    let (cfg_count, cmp_count, lnk_count) = ds.collection.counts_by_phase();
    let build_count = ds.build_count();
    let clangd_count = ds.clangd_count();
    let total = ds.collection.len();
    let errs = ds.collection.error_count();
    let warns = ds.collection.warning_count();
    let notes = ds.collection.note_count();
    let has_navigable = ds
        .collection
        .items
        .iter()
        .any(BuildDiagnostic::is_navigable);

    let src_btn = |id: &'static str,
                   label: String,
                   target: DiagnosticSourceFilter,
                   active: bool,
                   cx: &mut Context<PinaraWorkbench>| {
        let btn = Button::new(id).xsmall().label(label).on_click(cx.listener(
            move |this, _, _window, cx| {
                this.set_diagnostic_source_filter(target, cx);
            },
        ));
        if active { btn.primary() } else { btn.ghost() }
    };

    let phase_btn = |id: &'static str,
                     label: String,
                     target: DiagnosticPhaseFilter,
                     active: bool,
                     cx: &mut Context<PinaraWorkbench>| {
        let btn = Button::new(id).xsmall().label(label).on_click(cx.listener(
            move |this, _, _window, cx| {
                this.set_diagnostic_phase_filter(target, cx);
            },
        ));
        if active { btn.primary() } else { btn.ghost() }
    };

    let sev_btn = |id: &'static str,
                   label: String,
                   target: DiagnosticSeverityFilter,
                   active: bool,
                   cx: &mut Context<PinaraWorkbench>| {
        let btn = Button::new(id).xsmall().label(label).on_click(cx.listener(
            move |this, _, _window, cx| {
                this.set_diagnostic_severity_filter(target, cx);
            },
        ));
        if active { btn.primary() } else { btn.ghost() }
    };

    h_flex()
        .w_full()
        .px_3()
        .py_1()
        .gap_2()
        .justify_between()
        .items_center()
        .flex_wrap()
        .border_b_1()
        .border_color(border_color)
        .child(
            h_flex()
                .gap_1()
                .items_center()
                .flex_wrap()
                .child(src_btn(
                    "diag-src-all",
                    tr!("panels.diagnostics.filter_source_all", count = total),
                    DiagnosticSourceFilter::All,
                    ds.source_filter == DiagnosticSourceFilter::All,
                    cx,
                ))
                .child(src_btn(
                    "diag-src-build",
                    tr!(
                        "panels.diagnostics.filter_source_build",
                        count = build_count
                    ),
                    DiagnosticSourceFilter::BuildOnly,
                    ds.source_filter == DiagnosticSourceFilter::BuildOnly,
                    cx,
                ))
                .child(src_btn(
                    "diag-src-clangd",
                    format!("clangd ({clangd_count})"),
                    DiagnosticSourceFilter::ClangdOnly,
                    ds.source_filter == DiagnosticSourceFilter::ClangdOnly,
                    cx,
                ))
                .child(div().w(px(8.)))
                .child(phase_btn(
                    "diag-phase-all",
                    tr!("panels.diagnostics.filter_phase_all", count = total),
                    DiagnosticPhaseFilter::All,
                    ds.phase_filter == DiagnosticPhaseFilter::All,
                    cx,
                ))
                .child(phase_btn(
                    "diag-phase-cfg",
                    tr!(
                        "panels.diagnostics.filter_phase_configure",
                        count = cfg_count
                    ),
                    DiagnosticPhaseFilter::Configure,
                    ds.phase_filter == DiagnosticPhaseFilter::Configure,
                    cx,
                ))
                .child(phase_btn(
                    "diag-phase-compile",
                    tr!("panels.diagnostics.filter_phase_compile", count = cmp_count),
                    DiagnosticPhaseFilter::Compile,
                    ds.phase_filter == DiagnosticPhaseFilter::Compile,
                    cx,
                ))
                .child(phase_btn(
                    "diag-phase-link",
                    tr!("panels.diagnostics.filter_phase_link", count = lnk_count),
                    DiagnosticPhaseFilter::Link,
                    ds.phase_filter == DiagnosticPhaseFilter::Link,
                    cx,
                ))
                .child(div().w(px(8.)))
                .child(sev_btn(
                    "diag-sev-all",
                    tr!("panels.diagnostics.filter_severity_all").to_string(),
                    DiagnosticSeverityFilter::All,
                    ds.severity_filter == DiagnosticSeverityFilter::All,
                    cx,
                ))
                .child(sev_btn(
                    "diag-sev-err",
                    tr!("panels.diagnostics.filter_severity_error", count = errs),
                    DiagnosticSeverityFilter::ErrorsOnly,
                    ds.severity_filter == DiagnosticSeverityFilter::ErrorsOnly,
                    cx,
                ))
                .child(sev_btn(
                    "diag-sev-warn",
                    tr!("panels.diagnostics.filter_severity_warning", count = warns),
                    DiagnosticSeverityFilter::WarningsOnly,
                    ds.severity_filter == DiagnosticSeverityFilter::WarningsOnly,
                    cx,
                ))
                .when(notes > 0, |row| {
                    row.child(sev_btn(
                        "diag-sev-note",
                        tr!("panels.diagnostics.filter_severity_note", count = notes),
                        DiagnosticSeverityFilter::NotesOnly,
                        ds.severity_filter == DiagnosticSeverityFilter::NotesOnly,
                        cx,
                    ))
                }),
        )
        .child(
            h_flex()
                .gap_1()
                .items_center()
                .child(
                    Button::new("btn-diag-prev")
                        .ghost()
                        .xsmall()
                        .disabled(!has_navigable)
                        .label(tr!("panels.diagnostics.btn_prev"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.navigate_next_diagnostic(false, window, cx);
                        })),
                )
                .child(
                    Button::new("btn-diag-next")
                        .ghost()
                        .xsmall()
                        .disabled(!has_navigable)
                        .label(tr!("panels.diagnostics.btn_next"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.navigate_next_diagnostic(true, window, cx);
                        })),
                )
                .child(
                    Button::new("btn-diag-view-raw-log")
                        .ghost()
                        .small()
                        .compact()
                        .icon(PinaraIcon::FileText)
                        .label(tr!("panels.diagnostics.btn_full_log"))
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.open_results_tab(ResultsTab::Output, cx);
                        })),
                ),
        )
        .into_any_element()
}

#[inline(never)]
fn render_unrecognized_failure_banner(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    if !wb
        .build_panel
        .diagnostics
        .collection
        .has_unrecognized_failure_output
    {
        return None;
    }
    let warn_bg = cx.theme().warning.opacity(0.16);
    let border_color = cx.theme().border;
    Some(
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
            .child(
                div()
                    .text_xs()
                    .child(tr!("panels.diagnostics.unrecognized_banner")),
            )
            .child(
                Button::new("btn-diag-open-raw-build-log")
                    .primary()
                    .xsmall()
                    .label(tr!("panels.diagnostics.btn_open_raw_log"))
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.open_results_tab(ResultsTab::Output, cx);
                    })),
            )
            .into_any_element(),
    )
}

#[inline(never)]
fn render_diagnostics_list(
    wb: &PinaraWorkbench,
    window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let ds = &wb.build_panel.diagnostics;
    let filtered = ds.filtered_items();
    let total_filtered = filtered.len();
    let truncated = total_filtered.saturating_sub(MAX_RENDERED_DIAGNOSTICS);
    let selected_id = ds.selected_id;
    let ws_root = wb.workspace_root_path().map(Path::to_path_buf);
    let muted_fg = cx.theme().muted_foreground;
    let scroll_handle = ds.scroll_handle.clone();

    let rows: Vec<AnyElement> = filtered
        .into_iter()
        .take(MAX_RENDERED_DIAGNOSTICS)
        .map(|diag| {
            render_diagnostic_row(
                diag,
                selected_id == Some(diag.id),
                ws_root.as_deref(),
                window,
                cx,
            )
        })
        .collect();

    let is_empty = rows.is_empty();
    let empty_text = if ds.collection.is_empty() {
        tr!("panels.diagnostics.empty_none")
    } else {
        tr!("panels.diagnostics.empty_filtered")
    };

    div()
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(
            v_flex()
                .id("diagnostics-list-scroll")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&scroll_handle)
                .px_3()
                .py_1()
                .gap_1()
                .when(is_empty, |el| {
                    el.child(div().text_xs().text_color(muted_fg).child(empty_text))
                })
                .children(rows)
                .when(truncated > 0, |el| {
                    el.child(div().text_xs().text_color(muted_fg).child(tr!(
                        "panels.diagnostics.truncated_notice",
                        max = MAX_RENDERED_DIAGNOSTICS,
                        total = total_filtered,
                        hidden = truncated
                    )))
                }),
        )
        .vertical_scrollbar(&scroll_handle)
        .into_any_element()
}

#[inline(never)]
fn render_diagnostic_row(
    diag: &BuildDiagnostic,
    is_selected: bool,
    ws_root: Option<&Path>,
    window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let diag_id = diag.id;
    let border_color = cx.theme().border;
    let muted_fg = cx.theme().muted_foreground;
    let mono_font = cx.theme().mono_font_family.clone();
    let row_bg = if is_selected {
        cx.theme().accent.opacity(0.14)
    } else {
        cx.theme().background.opacity(0.55)
    };
    let hover_bg = cx.theme().accent.opacity(0.1);
    let danger_bg = cx.theme().danger.opacity(0.12);

    let sev_tag = match diag.severity {
        DiagnosticSeverity::Error => Tag::danger()
            .small()
            .child(tr!("panels.diagnostics.severity_error")),
        DiagnosticSeverity::Warning => Tag::warning()
            .small()
            .child(tr!("panels.diagnostics.severity_warning")),
        DiagnosticSeverity::Note => Tag::info()
            .small()
            .child(tr!("panels.diagnostics.severity_note")),
        DiagnosticSeverity::Info => Tag::secondary()
            .small()
            .child(tr!("panels.diagnostics.severity_info")),
    };
    let source_tag = Tag::secondary().small().child(diag.source.badge_label());
    let phase_tag = Tag::secondary().small().child(diag.phase.label());

    let location_label = diag.display_location(ws_root);
    let missing_file_suffix = if diag.raw_path.is_some() && !diag.path_exists {
        tr!("panels.diagnostics.missing_file_suffix")
    } else {
        ""
    };
    let headline = match &diag.code {
        Some(code) => format!("{} [{code}]", diag.message),
        None => diag.message.clone(),
    };

    let overflow_card = diag.memory_overflow.as_ref().map(|ov| {
        render_memory_overflow_card(ov, mono_font.clone(), border_color, danger_bg, muted_fg)
    });

    let has_details =
        !diag.related.is_empty() || !diag.include_stack.is_empty() || diag.raw_lines.len() > 1;
    let show_details = is_selected && has_details;
    let details_view = if has_details {
        motion::collapsible_reveal(
            ("diag-details", diag_id as usize),
            show_details,
            window,
            cx,
            |_window, cx| {
                render_diagnostic_details(
                    diag,
                    ws_root,
                    mono_font.clone(),
                    border_color,
                    muted_fg,
                    cx,
                )
            },
        )
    } else {
        None
    };

    v_flex()
        .id(("pinara-diag-row", diag_id as usize))
        .w_full()
        .px_2()
        .py_1()
        .gap_1()
        .rounded_sm()
        .bg(row_bg)
        .hover(move |s| s.bg(hover_bg))
        .border_1()
        .border_color(border_color)
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, window, cx| {
            this.navigate_to_diagnostic(diag_id, window, cx);
        }))
        .child(
            h_flex()
                .w_full()
                .gap_2()
                .justify_between()
                .items_center()
                .flex_wrap()
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .flex_wrap()
                        .child(sev_tag)
                        .child(source_tag)
                        .child(phase_tag)
                        .child(div().text_xs().child(headline)),
                )
                .when_some(location_label, |row, loc| {
                    row.child(
                        div()
                            .text_xs()
                            .font_family(mono_font.clone())
                            .text_color(muted_fg)
                            .child(format!("{loc}{missing_file_suffix}")),
                    )
                }),
        )
        .children(overflow_card)
        .children(details_view)
        .into_any_element()
}

#[inline(never)]
fn render_memory_overflow_card(
    detail: &MemoryOverflowDetail,
    mono_font: SharedString,
    border_color: Hsla,
    danger_bg: Hsla,
    muted_fg: Hsla,
) -> AnyElement {
    let not_reported = tr!("panels.diagnostics.not_reported");
    let overflow = detail
        .overflow_bytes
        .map(|b| format!("{b} bytes"))
        .unwrap_or_else(|| not_reported.to_string());
    let meta = tr!(
        "panels.diagnostics.memory_overflow_meta",
        region = detail.region.as_deref().unwrap_or(not_reported),
        section = detail.section.as_deref().unwrap_or(not_reported),
        overflow = overflow
    );
    let raw_lines: Vec<SharedString> = detail
        .raw_lines
        .iter()
        .cloned()
        .map(SharedString::from)
        .collect();

    v_flex()
        .w_full()
        .px_2()
        .py_1()
        .gap_0p5()
        .rounded_sm()
        .bg(danger_bg)
        .border_1()
        .border_color(border_color)
        .child(div().text_xs().child(meta))
        .children(raw_lines.into_iter().map(move |line| {
            div()
                .text_xs()
                .font_family(mono_font.clone())
                .text_color(muted_fg)
                .child(line)
        }))
        .into_any_element()
}

#[inline(never)]
fn render_diagnostic_details(
    diag: &BuildDiagnostic,
    ws_root: Option<&Path>,
    mono_font: SharedString,
    border_color: Hsla,
    muted_fg: Hsla,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let diag_id = diag.id;
    let related_rows: Vec<AnyElement> = diag
        .related
        .iter()
        .enumerate()
        .map(|(idx, rel)| {
            render_related_location_row(
                ("diag-rel", (diag_id as usize).saturating_mul(1000) + idx),
                rel,
                ws_root,
                mono_font.clone(),
                muted_fg,
                cx,
            )
        })
        .collect();

    let include_rows: Vec<AnyElement> = diag
        .include_stack
        .iter()
        .enumerate()
        .map(|(idx, rel)| {
            render_related_location_row(
                ("diag-inc", (diag_id as usize).saturating_mul(1000) + idx),
                rel,
                ws_root,
                mono_font.clone(),
                muted_fg,
                cx,
            )
        })
        .collect();

    // Show up to 6 raw snippet lines (GCC source/caret or CMake multiline body)
    let raw_snippet: Vec<SharedString> =
        if diag.memory_overflow.is_none() && diag.raw_lines.len() > 1 {
            diag.raw_lines
                .iter()
                .take(6)
                .cloned()
                .map(SharedString::from)
                .collect()
        } else {
            Vec::new()
        };

    v_flex()
        .w_full()
        .pl_3()
        .pt_1()
        .gap_0p5()
        .border_t_1()
        .border_color(border_color)
        .children(related_rows)
        .children(include_rows)
        .children(raw_snippet.into_iter().map(move |line| {
            div()
                .text_xs()
                .font_family(mono_font.clone())
                .text_color(muted_fg)
                .child(line)
        }))
        .into_any_element()
}

#[inline(never)]
fn render_related_location_row(
    id: (&'static str, usize),
    rel: &RelatedDiagnosticLocation,
    ws_root: Option<&Path>,
    mono_font: SharedString,
    muted_fg: Hsla,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let loc_base = rel
        .resolved_path
        .as_deref()
        .map(|p| format_display_path(p, ws_root))
        .unwrap_or_else(|| rel.raw_path.clone());
    let loc_text = match (rel.line, rel.column) {
        (Some(l), Some(c)) => format!("{loc_base}:{l}:{c}"),
        (Some(l), None) => format!("{loc_base}:{l}"),
        (None, _) => loc_base,
    };

    let target_path = rel
        .resolved_path
        .clone()
        .unwrap_or_else(|| PathBuf::from(&rel.raw_path));
    let path_exists = rel.path_exists;
    let line = rel.line;
    let column = rel.column;
    let unit = rel.column_unit;

    h_flex()
        .id(id)
        .w_full()
        .gap_2()
        .justify_between()
        .items_center()
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, window, cx| {
            cx.stop_propagation();
            this.navigate_to_location(
                target_path.clone(),
                path_exists,
                line,
                column,
                unit,
                window,
                cx,
            );
        }))
        .child(
            div()
                .text_xs()
                .text_color(muted_fg)
                .child(format!("↳ {}", rel.message)),
        )
        .child(
            div()
                .text_xs()
                .font_family(mono_font)
                .text_color(muted_fg)
                .child(loc_text),
        )
        .into_any_element()
}
