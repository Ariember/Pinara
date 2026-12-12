//! Sidebar full-text workspace search view and the inline "new file / new folder" name input.

use std::path::PathBuf;

use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Escape, Input, InputEvent, InputState, MoveDown, MoveUp},
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ListAlignment, ListState, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window, div, list, px,
};
use pinara_core::{DocumentId, tr};
use pinara_engine::process::CancelToken;
use pinara_engine::workspace::search::{TextReplacement, TextSearchOptions, TextSearchResult};

use crate::app::PinaraWorkbench;
use crate::icons::PinaraIcon;
use crate::ui;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SidebarView {
    #[default]
    Files,
    Search,
    Git,
    Cmake,
    Ssh,
}

pub struct WorkspaceSearchState {
    pub input: Entity<InputState>,
    pub include_input: Entity<InputState>,
    pub exclude_input: Entity<InputState>,
    pub replacement_input: Entity<InputState>,
    pub options: TextSearchOptions,
    pub selected: Option<usize>,
    pub preview: Option<ReplacementPreview>,
    pub pending_manual_save: std::collections::HashMap<DocumentId, u64>,
    /// Query of the most recently started search (results belong to it).
    pub query: String,
    pub epoch: u64,
    pub running: bool,
    pub cancel: Option<CancelToken>,
    pub task: Task<()>,
    pub result: Option<TextSearchResult>,
    pub(crate) list: ListState,
    files: usize,
    pub error: Option<String>,
}

pub struct ReplacementPreview {
    pub epoch: u64,
    pub workspace_epoch: pinara_core::WorkspaceEpoch,
    pub documents: Vec<ReplacementDocument>,
    pub query: String,
    pub replacement: String,
    pub options: TextSearchOptions,
}

pub struct ReplacementDocument {
    pub id: DocumentId,
    pub path: PathBuf,
    pub version: u64,
    pub source: String,
    pub edits: Vec<TextReplacement>,
}

/// Pending inline creation or rename of a file/folder inside the workspace.
pub struct NewEntryDraft {
    pub parent: PathBuf,
    pub is_dir: bool,
    /// When `Some`, commits as an inline rename of this existing path rather than creating a new entry.
    pub rename_from: Option<PathBuf>,
}

impl WorkspaceSearchState {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<PinaraWorkbench>,
    ) -> (Self, Vec<Subscription>) {
        let input =
            cx.new(|cx| crate::language::input(window, cx, || tr!("panels.search.placeholder")));
        let include_input = cx.new(|cx| {
            crate::language::input(window, cx, || tr!("workbench.search_options.include_globs"))
        });
        let exclude_input = cx.new(|cx| {
            crate::language::input(window, cx, || tr!("workbench.search_options.exclude_globs"))
        });
        let replacement_input = cx.new(|cx| {
            crate::language::input(window, cx, || tr!("workbench.search_options.replacement"))
        });
        let sub = cx.subscribe_in(&input, window, |wb, entity, event, window, cx| {
            if entity.read(cx).is_composing() {
                return;
            }
            match event {
                InputEvent::PressEnter { .. } => {
                    let query = entity.read(cx).value().to_string();
                    if query == wb.workspace_search.query && wb.workspace_search.result.is_some() {
                        wb.open_selected_workspace_search_result(window, cx);
                    } else {
                        wb.start_workspace_search(query, window, cx);
                    }
                }
                InputEvent::Change
                    if entity.read(cx).value().as_ref() != wb.workspace_search.query =>
                {
                    wb.workspace_search.cancel();
                    wb.workspace_search.set_result(None);
                    wb.workspace_search.error = None;
                    cx.notify();
                }
                _ => {}
            }
        });
        let mut subscriptions = vec![sub];
        subscriptions.push(cx.observe_self(|wb, _| {
            wb.workspace_search
                .pending_manual_save
                .retain(|id, saved_version| {
                    wb.tabs
                        .get(id)
                        .is_some_and(|tab| tab.meta.saved_version == *saved_version)
                });
        }));
        for entity in [&include_input, &exclude_input, &replacement_input] {
            let replacement = entity == &replacement_input;
            subscriptions.push(cx.subscribe(entity, move |wb, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    wb.workspace_search.preview = None;
                    if !replacement {
                        wb.workspace_search.cancel();
                        wb.workspace_search.set_result(None);
                    }
                    cx.notify();
                }
            }));
        }
        (
            Self {
                input,
                include_input,
                exclude_input,
                replacement_input,
                options: TextSearchOptions::default(),
                selected: None,
                preview: None,
                pending_manual_save: Default::default(),
                query: String::new(),
                epoch: 0,
                running: false,
                cancel: None,
                task: Task::ready(()),
                result: None,
                list: ListState::new(0, ListAlignment::Top, px(44.)),
                files: 0,
                error: None,
            },
            subscriptions,
        )
    }

    pub fn set_result(&mut self, result: Option<TextSearchResult>) {
        let matches = result.as_ref().map_or(&[][..], |r| r.matches.as_slice());
        self.files = usize::from(!matches.is_empty())
            + matches
                .windows(2)
                .filter(|pair| pair[0].path != pair[1].path)
                .count();
        self.list.reset(matches.len());
        self.selected = (!matches.is_empty()).then_some(0);
        self.result = result;
    }

    pub fn cancel(&mut self) {
        self.preview = None;
        if let Some(c) = self.cancel.take() {
            c.cancel();
        }
        self.epoch = self.epoch.saturating_add(1);
        self.task = Task::ready(());
        self.running = false;
    }
}

impl Drop for WorkspaceSearchState {
    fn drop(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
    }
}

#[inline(never)]
pub fn render_workspace_search_view(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let st = &wb.workspace_search;
    let muted_fg = cx.theme().muted_foreground;
    let root = wb.workspace_root_path().map(|p| p.to_path_buf());

    let summary: Option<String> = if st.running {
        Some(tr!("panels.search.searching").to_string())
    } else if let Some(err) = &st.error {
        Some(err.clone())
    } else {
        st.result.as_ref().map(|r| {
            let files = st.files;
            if r.matches.is_empty() {
                tr!(
                    "panels.search.no_matches",
                    query = st.query,
                    files = r.files_scanned
                )
            } else if r.truncated {
                tr!(
                    "panels.search.results_summary_truncated",
                    matches = r.matches.len(),
                    files = files
                )
            } else {
                tr!(
                    "panels.search.results_summary",
                    matches = r.matches.len(),
                    files = files
                )
            }
        })
    };

    let no_root = root.is_none();
    let hits = list(
        st.list.clone(),
        cx.processor(move |wb, ix: usize, _, cx| {
            let result = wb.workspace_search.result.as_ref().unwrap();
            let m = &result.matches[ix];
            let mut row = v_flex().w_full();
            if ix == 0 || result.matches[ix - 1].path != m.path {
                let name = m
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let rel_dir = root
                    .as_ref()
                    .and_then(|r| m.path.parent()?.strip_prefix(r).ok())
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                row = row.child(
                    h_flex()
                        .w_full()
                        .h(px(24.))
                        .px_2()
                        .mt_1()
                        .gap_1p5()
                        .items_center()
                        .child(ui::file_type_icon(&name, cx))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(13.))
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .child(name),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(muted_fg)
                                .child(rel_dir),
                        ),
                );
            }
            row.child(
                h_flex()
                    .id(SharedString::from(format!("search-hit-{ix}")))
                    .w_full()
                    .h(px(22.))
                    .pl(px(30.))
                    .pr_2()
                    .gap_2()
                    .items_center()
                    .cursor_pointer()
                    .when(wb.workspace_search.selected == Some(ix), |row| {
                        row.bg(cx.theme().sidebar_accent)
                    })
                    .hover(|s| s.bg(cx.theme().sidebar_accent))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.workspace_search.selected = Some(ix);
                        this.open_selected_workspace_search_result(window, cx);
                    }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.))
                            .text_color(muted_fg)
                            .child(m.line.to_string()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .child(m.preview.clone()),
                    ),
            )
            .into_any_element()
        }),
    )
    .size_full();

    v_flex()
        .id("workspace-search-view")
        .size_full()
        .min_h_0()
        .capture_action(cx.listener(|wb, _: &MoveUp, _, cx| {
            if !wb.workspace_search_is_composing(cx) {
                wb.move_workspace_search_result(true, cx);
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(|wb, _: &MoveDown, _, cx| {
            if !wb.workspace_search_is_composing(cx) {
                wb.move_workspace_search_result(false, cx);
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(|wb, _: &Escape, _, cx| {
            if !wb.workspace_search_is_composing(cx) {
                wb.cancel_workspace_search(cx);
            }
            cx.stop_propagation();
        }))
        .child(
            div().px_2().pb_1().child(
                Input::new(&st.input)
                    .small()
                    .cleanable(true)
                    .prefix(PinaraIcon::Search.sized(15.).text_color(muted_fg)),
            ),
        )
        .child(render_search_options(wb, cx))
        .child(render_replacement_preview(wb, cx))
        .when_some(summary, |el, text| {
            el.child(
                div()
                    .px_2p5()
                    .py_0p5()
                    .text_size(px(12.))
                    .text_color(muted_fg)
                    .child(text),
            )
        })
        .when(no_root, |el| {
            el.child(
                div()
                    .px_2p5()
                    .text_size(px(12.))
                    .text_color(muted_fg)
                    .child(tr!("panels.search.open_folder_hint")),
            )
        })
        .child(
            div()
                .id("workspace-search-results")
                .relative()
                .w_full()
                .flex_1()
                .min_h_0()
                .child(hits)
                .vertical_scrollbar(&st.list),
        )
        .into_any_element()
}

#[inline(never)]
fn render_search_options(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let search = &wb.workspace_search;
    let composing = wb.workspace_search_is_composing(cx);
    let accent = cx.theme().accent;
    let mut toggles = h_flex().gap_1().flex_wrap();
    for (index, label, tooltip, enabled) in [
        (
            0_usize,
            "Aa",
            tr!("workbench.search_options.case_sensitive"),
            search.options.case_sensitive,
        ),
        (
            1,
            "ab",
            tr!("workbench.search_options.whole_word"),
            search.options.whole_word,
        ),
        (
            2,
            ".*",
            tr!("workbench.search_options.regular_expression"),
            search.options.regular_expression,
        ),
    ] {
        toggles = toggles.child(
            Button::new(("workspace-search-option", index))
                .ghost()
                .xsmall()
                .label(label)
                .tooltip(tooltip)
                .disabled(composing)
                .when(enabled, |button| button.bg(accent))
                .on_click(cx.listener(move |wb, _, _, cx| {
                    if wb.workspace_search_is_composing(cx) {
                        return;
                    }
                    let options = &mut wb.workspace_search.options;
                    match index {
                        0 => options.case_sensitive = !options.case_sensitive,
                        1 => options.whole_word = !options.whole_word,
                        _ => options.regular_expression = !options.regular_expression,
                    }
                    wb.workspace_search.cancel();
                    wb.workspace_search.set_result(None);
                    wb.workspace_search.error = None;
                    cx.notify();
                })),
        );
    }
    v_flex()
        .px_2()
        .gap_1()
        .flex_shrink_0()
        .child(
            toggles
                .child(
                    Button::new("workspace-search-run")
                        .ghost()
                        .xsmall()
                        .label(tr!("workbench.search_options.run"))
                        .disabled(composing || wb.workspace_root_path().is_none())
                        .on_click(cx.listener(|wb, _, window, cx| {
                            let query = wb.workspace_search.input.read(cx).value().to_string();
                            wb.start_workspace_search(query, window, cx);
                        })),
                )
                .when(search.running, |row| {
                    row.child(
                        Button::new("workspace-search-cancel")
                            .ghost()
                            .xsmall()
                            .label(tr!("workbench.search_options.cancel"))
                            .on_click(cx.listener(|wb, _, _, cx| wb.cancel_workspace_search(cx))),
                    )
                }),
        )
        .child(Input::new(&search.include_input).xsmall())
        .child(Input::new(&search.exclude_input).xsmall())
        .child(
            h_flex()
                .gap_1()
                .flex_wrap()
                .child(
                    Button::new("workspace-search-prev")
                        .ghost()
                        .xsmall()
                        .label(tr!("workbench.search_options.previous"))
                        .disabled(composing || search.selected.is_none())
                        .on_click(
                            cx.listener(|wb, _, _, cx| wb.move_workspace_search_result(true, cx)),
                        ),
                )
                .child(
                    Button::new("workspace-search-next")
                        .ghost()
                        .xsmall()
                        .label(tr!("workbench.search_options.next"))
                        .disabled(composing || search.selected.is_none())
                        .on_click(
                            cx.listener(|wb, _, _, cx| wb.move_workspace_search_result(false, cx)),
                        ),
                )
                .child(
                    Button::new("workspace-search-open")
                        .ghost()
                        .xsmall()
                        .label(tr!("workbench.search_options.open_selected"))
                        .disabled(composing || search.selected.is_none())
                        .on_click(cx.listener(|wb, _, window, cx| {
                            wb.open_selected_workspace_search_result(window, cx)
                        })),
                ),
        )
        .child(Input::new(&search.replacement_input).xsmall())
        .child(
            Button::new("workspace-search-preview")
                .ghost()
                .xsmall()
                .label(tr!("workbench.search_options.preview"))
                .disabled(
                    composing
                        || wb.workspace_root_path().is_none()
                        || search.input.read(cx).value().is_empty(),
                )
                .on_click(cx.listener(|wb, _, _, cx| wb.preview_workspace_search_replacements(cx))),
        )
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(tr!("workbench.search_options.scope")),
        )
        .into_any_element()
}

#[inline(never)]
fn render_replacement_preview(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let Some(preview) = &wb.workspace_search.preview else {
        return div().into_any_element();
    };
    let mut changes = v_flex()
        .id("workspace-replace-preview")
        .max_h(px(240.))
        .overflow_y_scroll()
        .gap_1();
    for document in &preview.documents {
        changes = changes.child(
            div()
                .text_xs()
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .child(
                    document
                        .path
                        .strip_prefix(wb.workspace_root_path().unwrap_or(std::path::Path::new("")))
                        .unwrap_or(&document.path)
                        .display()
                        .to_string(),
                ),
        );
        for edit in &document.edits {
            let before: String = document.source[edit.range.clone()]
                .chars()
                .take(160)
                .collect();
            let after: String = edit.text.chars().take(160).collect();
            changes = changes.child(div().text_xs().child(format!("− {before}\n+ {after}")));
        }
    }
    let count: usize = preview
        .documents
        .iter()
        .map(|document| document.edits.len())
        .sum();
    v_flex()
        .px_2()
        .py_1()
        .gap_1()
        .flex_shrink_0()
        .child(div().text_xs().child(tr!(
            "workbench.search_options.preview_summary",
            files = preview.documents.len(),
            matches = count
        )))
        .child(changes)
        .child(
            h_flex()
                .gap_1()
                .flex_wrap()
                .child(
                    Button::new("workspace-replace-apply")
                        .primary()
                        .xsmall()
                        .label(tr!("workbench.search_options.apply"))
                        .disabled(wb.workspace_search_is_composing(cx))
                        .on_click(cx.listener(|wb, _, window, cx| {
                            wb.apply_workspace_search_replacements(window, cx)
                        })),
                )
                .child(
                    Button::new("workspace-replace-dismiss")
                        .ghost()
                        .xsmall()
                        .label(tr!("workbench.search_options.dismiss"))
                        .on_click(cx.listener(|wb, _, _, cx| {
                            wb.workspace_search.preview = None;
                            cx.notify();
                        })),
                ),
        )
        .into_any_element()
}
