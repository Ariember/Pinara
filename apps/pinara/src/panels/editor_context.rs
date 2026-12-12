//! Editor right-click context menu and companion views:
//! - Bookmarks (`添加书签` / `移除书签` / `列出书签`) with gutter icon decorations & modal picker
//! - LSP References (`查找引用`, `Shift+F12`) bottom panel tab
//! - Git Selection History (`显示所选代码的历史`, `git log -L`) split commit/diff modal
//! - Git Line Blame (`逐行追溯`, `git blame --porcelain`) inline annotations + active-line bar

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gpui_kit::base::input::{Copy as EditorCopy, Cut as EditorCut, Paste as EditorPaste};
use gpui_kit::component::{
    ActiveTheme as _, Side, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{PopupMenu, PopupMenuItem},
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Entity, Focusable as _, FontWeight, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, StatefulInteractiveElement as _, Styled as _, Task, Window,
    div, px,
};
use pinara_core::{
    ColumnUnit, DocumentId, FilePathKey, GitSelectionHistoryEntry, LspPosition,
    LspPositionEncoding, strip_windows_verbatim_prefix, tr,
};
use pinara_engine::process::CancelToken;

use crate::app::{
    FindReferences, FormatDocument, PasteAsPlainText, PinaraWorkbench, ToggleBreakpoint,
    TriggerLspDefinition,
};
use crate::editor::lsp_bridge::LspDefinitionNavTarget;
use crate::icons::PinaraIcon;
use crate::ui::Tag;

/// A single bookmarked line in an open or previously opened workspace file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorBookmark {
    pub doc_id: Option<DocumentId>,
    pub path: Option<PathBuf>,
    pub path_key: Option<FilePathKey>,
    pub display_path: String,
    pub line_1based: u32,
    pub preview: String,
}

impl EditorBookmark {
    pub fn matches_tab(&self, doc_id: DocumentId, path_key: Option<&FilePathKey>) -> bool {
        if let (Some(a), Some(b)) = (self.path_key.as_ref(), path_key) {
            return a == b;
        }
        self.doc_id == Some(doc_id)
    }
}

/// A single symbol reference returned by LSP `textDocument/references`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceResultItem {
    pub uri: String,
    pub path: Option<PathBuf>,
    pub display_path: String,
    pub lsp_position: LspPosition,
    pub encoding: LspPositionEncoding,
    pub line_1based: u32,
    pub col_1based: u32,
    pub preview: String,
}

/// Workbench state backing editor context-menu capabilities.
pub struct EditorContextState {
    // Bookmarks
    pub bookmarks: Vec<EditorBookmark>,
    pub bookmarks_modal_open: bool,

    // LSP Find References (`Shift+F12`)
    pub references_loading: bool,
    pub references_symbol: String,
    pub references_items: Vec<ReferenceResultItem>,
    pub references_error: Option<String>,
    pub references_epoch: u64,
    pub references_cancel: Option<CancelToken>,
    pub references_task: Task<()>,

    // Git Selection History (`git log -L`)
    pub history_modal_open: bool,
    pub history_loading: bool,
    pub history_title: String,
    pub history_entries: Vec<GitSelectionHistoryEntry>,
    pub history_selected_ix: usize,
    pub history_error: Option<String>,
    pub history_epoch: u64,
    pub history_cancel: Option<CancelToken>,
    pub history_task: Task<()>,

    // Git Blame (`逐行追溯`)
    pub blame_loading_doc: Option<DocumentId>,
    pub blame_tasks: HashMap<DocumentId, (CancelToken, Task<()>)>,
}

impl Default for EditorContextState {
    fn default() -> Self {
        Self::new()
    }
}

impl EditorContextState {
    pub fn new() -> Self {
        Self {
            bookmarks: Vec::new(),
            bookmarks_modal_open: false,
            references_loading: false,
            references_symbol: String::new(),
            references_items: Vec::new(),
            references_error: None,
            references_epoch: 0,
            references_cancel: None,
            references_task: Task::ready(()),
            history_modal_open: false,
            history_loading: false,
            history_title: String::new(),
            history_entries: Vec::new(),
            history_selected_ix: 0,
            history_error: None,
            history_epoch: 0,
            history_cancel: None,
            history_task: Task::ready(()),
            blame_loading_doc: None,
            blame_tasks: HashMap::new(),
        }
    }

    pub fn cancel_all(&mut self) {
        if let Some(cancel) = self.references_cancel.take() {
            cancel.cancel();
        }
        if let Some(cancel) = self.history_cancel.take() {
            cancel.cancel();
        }
        for (_, (cancel, _)) in self.blame_tasks.drain() {
            cancel.cancel();
        }
    }

    pub fn has_bookmark(
        &self,
        doc_id: DocumentId,
        path_key: Option<&FilePathKey>,
        line_1based: u32,
    ) -> bool {
        self.bookmarks
            .iter()
            .any(|b| b.line_1based == line_1based && b.matches_tab(doc_id, path_key))
    }

    pub fn add_bookmark(&mut self, item: EditorBookmark) -> bool {
        if self.bookmarks.iter().any(|b| {
            b.line_1based == item.line_1based
                && match (&b.path_key, &item.path_key) {
                    (Some(a), Some(c)) => a == c,
                    _ => b.doc_id == item.doc_id,
                }
        }) {
            return false;
        }
        self.bookmarks.push(item);
        self.bookmarks.sort_by(|a, b| {
            a.display_path
                .cmp(&b.display_path)
                .then(a.line_1based.cmp(&b.line_1based))
        });
        true
    }

    pub fn remove_bookmark(
        &mut self,
        doc_id: DocumentId,
        path_key: Option<&FilePathKey>,
        line_1based: u32,
    ) -> bool {
        let before = self.bookmarks.len();
        self.bookmarks
            .retain(|b| !(b.line_1based == line_1based && b.matches_tab(doc_id, path_key)));
        self.bookmarks.len() != before
    }

    pub fn bookmark_rows_for_tab(
        &self,
        doc_id: DocumentId,
        path_key: Option<&FilePathKey>,
    ) -> Vec<usize> {
        self.bookmarks
            .iter()
            .filter(|b| b.matches_tab(doc_id, path_key))
            .map(|b| b.line_1based.saturating_sub(1) as usize)
            .collect()
    }
}

/// Computes a Git repository-relative `/` path when `file_path` resides inside `repo_root`.
pub fn repo_relative_path(repo_root: &Path, file_path: &Path) -> Option<String> {
    let clean_repo = strip_windows_verbatim_prefix(repo_root);
    let clean_file = strip_windows_verbatim_prefix(file_path);
    if let Ok(rel) = clean_file.strip_prefix(&clean_repo) {
        let s = rel.to_string_lossy().replace('\\', "/");
        return (!s.is_empty()).then_some(s);
    }
    #[cfg(windows)]
    {
        let repo_str = clean_repo
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_string();
        let file_str = clean_file.to_string_lossy().replace('\\', "/");
        if file_str.len() > repo_str.len()
            && file_str
                .get(..repo_str.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(&repo_str))
            && file_str.as_bytes().get(repo_str.len()) == Some(&b'/')
        {
            let rest = &file_str[repo_str.len() + 1..];
            return (!rest.is_empty()).then(|| rest.to_string());
        }
    }
    None
}

/// Builds the themed GPUI right-click context menu for an active editor tab.
///
/// Replicates all requested groups and shortcuts in exact order:
/// 1. 转到定义 (`F12`), 查找引用 (`Shift+F12`)
/// 2. 添加书签, 移除书签, 列出书签
/// 3. 格式化文档 (`Shift+Alt+F`), 格式化所选内容
/// 4. 剪切 (`Ctrl+X`), 复制 (`Ctrl+C`), 粘贴 (`Ctrl+V`), 粘贴为纯文本 (`Ctrl+Shift+Alt+V`), 复制代码引用
/// 5. 显示所选代码的历史, 逐行追溯
pub fn build_editor_context_menu(
    view: Entity<PinaraWorkbench>,
    doc_id: DocumentId,
    menu: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let snapshot = {
        let wb = view.read(cx);
        wb.tabs.get(&doc_id).map(|tab| {
            let editor_focus = tab.editor.entity().focus_handle(cx);
            let is_readonly = tab.is_readonly();
            let has_selection = tab.editor.has_selection(cx);
            let current_line_1based = tab.editor.cursor_position(cx).line + 1;
            let path_key = (!tab.meta.is_untitled).then_some(&tab.meta.path_key);
            let has_bookmark_here =
                wb.editor_context
                    .has_bookmark(doc_id, path_key, current_line_1based);
            let can_git = !tab.meta.is_untitled
                && wb.git_panel.snapshot.as_ref().is_some_and(|snap| {
                    repo_relative_path(&snap.repo_root, &tab.meta.path).is_some()
                });
            let blame_active = tab.editor.has_blame_active();
            (
                editor_focus,
                is_readonly,
                has_selection,
                has_bookmark_here,
                can_git,
                blame_active,
            )
        })
    };

    let Some((editor_focus, is_readonly, has_selection, has_bookmark_here, can_git, blame_active)) =
        snapshot
    else {
        return menu;
    };

    let v_add_bm = view.clone();
    let v_rm_bm = view.clone();
    let v_list_bm = view.clone();
    let v_fmt_sel = view.clone();
    let v_copy_ref = view.clone();
    let v_sel_hist = view.clone();
    let v_blame = view.clone();

    let language = view.read(cx).tabs[&doc_id].editor.language_id();
    let menu = menu
        .min_w(px(228.))
        .check_side(Side::Right)
        .action_context(editor_focus);
    crate::app::commands::menus::extend(menu, language, is_readonly, window, cx)
        .separator()
        // Group 1: LSP navigation
        .menu(
            tr!("panels.editor_context.menu_go_to_definition"),
            Box::new(TriggerLspDefinition),
        )
        .menu(
            tr!("panels.editor_context.menu_find_references"),
            Box::new(FindReferences),
        )
        .separator()
        .menu(
            tr!("panels.editor_context.menu_toggle_breakpoint"),
            Box::new(ToggleBreakpoint),
        )
        // Group 2: Bookmarks
        .item(
            PopupMenuItem::new(tr!("panels.editor_context.menu_add_bookmark"))
                .disabled(has_bookmark_here)
                .on_click(move |_, _window, cx| {
                    v_add_bm.update(cx, |this, cx| {
                        this.add_bookmark_at_active_line(cx);
                    });
                }),
        )
        .item(
            PopupMenuItem::new(tr!("panels.editor_context.menu_remove_bookmark"))
                .disabled(!has_bookmark_here)
                .on_click(move |_, _window, cx| {
                    v_rm_bm.update(cx, |this, cx| {
                        this.remove_bookmark_at_active_line(cx);
                    });
                }),
        )
        .item(
            PopupMenuItem::new(tr!("panels.editor_context.menu_list_bookmarks")).on_click(
                move |_, _window, cx| {
                    v_list_bm.update(cx, |this, cx| {
                        this.open_bookmarks_modal(cx);
                    });
                },
            ),
        )
        .separator()
        // Group 3: Formatting
        .menu_with_disabled(
            tr!("panels.editor_context.menu_format_document"),
            Box::new(FormatDocument),
            is_readonly,
        )
        .item(
            PopupMenuItem::new(tr!("panels.editor_context.menu_format_selection"))
                .disabled(is_readonly || !has_selection)
                .on_click(move |_, window, cx| {
                    v_fmt_sel.update(cx, |this, cx| {
                        this.format_active_selection(window, cx);
                    });
                }),
        )
        .separator()
        // Group 4: Clipboard & code reference
        .menu_with_disabled(
            tr!("panels.editor_context.menu_cut"),
            Box::new(EditorCut),
            is_readonly || !has_selection,
        )
        .menu_with_disabled(
            tr!("panels.editor_context.menu_copy"),
            Box::new(EditorCopy),
            !has_selection,
        )
        .menu_with_disabled(
            tr!("panels.editor_context.menu_paste"),
            Box::new(EditorPaste),
            is_readonly,
        )
        .menu_with_disabled(
            tr!("panels.editor_context.menu_paste_plain_text"),
            Box::new(PasteAsPlainText),
            is_readonly,
        )
        .item(
            PopupMenuItem::new(tr!("panels.editor_context.menu_copy_code_ref")).on_click(
                move |_, _window, cx| {
                    v_copy_ref.update(cx, |this, cx| {
                        this.copy_active_code_reference(cx);
                    });
                },
            ),
        )
        .separator()
        // Group 5: Git line history & blame
        .item(
            PopupMenuItem::new(tr!("panels.editor_context.menu_selection_history"))
                .disabled(!can_git)
                .on_click(move |_, window, cx| {
                    v_sel_hist.update(cx, |this, cx| {
                        this.show_active_selection_history(window, cx);
                    });
                }),
        )
        .item(
            PopupMenuItem::new(tr!("panels.editor_context.menu_git_blame"))
                .checked(blame_active)
                .disabled(!can_git)
                .on_click(move |_, window, cx| {
                    v_blame.update(cx, |this, cx| {
                        this.toggle_active_git_blame(window, cx);
                    });
                }),
        )
}

/// Slim dismissible bar above the editor showing active-line Git Blame details when `逐行追溯` is active.
#[inline(never)]
pub fn render_blame_status_bar(
    wb: &PinaraWorkbench,
    _window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    let tab = wb.active_tab_ref()?;
    let doc_id = tab.meta.id;
    let is_loading = wb.editor_context.blame_loading_doc == Some(doc_id);
    let active = tab.editor.has_blame_active();
    if !active && !is_loading {
        return None;
    }

    let theme = cx.theme();
    let bg = theme.popover;
    let border_color = theme.border;
    let fg = theme.foreground;
    let muted_fg = theme.muted_foreground;
    let primary = theme.primary;

    let current_line_1based = tab.editor.cursor_position(cx).line + 1;
    let detail_text = if is_loading {
        tr!("panels.editor_context.blame_loading").to_string()
    } else if let Some(entry) = tab.editor.blame_line_at(current_line_1based) {
        if entry.is_uncommitted {
            tr!(
                "panels.editor_context.blame_uncommitted",
                line = current_line_1based
            )
        } else {
            format!(
                "L{current_line_1based} · {} · {} · {} — {}",
                entry.short_hash, entry.author, entry.date_short, entry.summary
            )
        }
    } else {
        tr!(
            "panels.editor_context.blame_no_entry",
            line = current_line_1based
        )
    };

    Some(
        h_flex()
            .id("pinara-blame-status-bar")
            .w_full()
            .h(px(28.))
            .flex_shrink_0()
            .px_2p5()
            .gap_2()
            .items_center()
            .justify_between()
            .bg(bg)
            .border_b_1()
            .border_color(border_color)
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(PinaraIcon::GitCommit.sized(13.5).text_color(primary))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(fg)
                            .flex_shrink_0()
                            .child(tr!("panels.editor_context.blame_title")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted_fg)
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(detail_text),
                    ),
            )
            .child(
                Button::new("blame-bar-close")
                    .ghost()
                    .xsmall()
                    .icon(PinaraIcon::Close)
                    .label(tr!("panels.editor_context.blame_close"))
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.clear_git_blame_for_doc(doc_id, cx);
                    })),
            )
            .into_any_element(),
    )
}

/// Bottom panel body for `ResultsTab::References` (`查找引用`, `Shift+F12`).
#[inline(never)]
pub fn render_references_panel_body(
    wb: &PinaraWorkbench,
    _window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted_fg = theme.muted_foreground;
    let border_color = theme.border;
    let hover_bg = theme.list_hover;
    let primary = theme.primary;
    let danger = theme.danger;

    let ctx = &wb.editor_context;
    let header = h_flex()
        .w_full()
        .px_3()
        .py_1p5()
        .gap_2()
        .items_center()
        .justify_between()
        .border_b_1()
        .border_color(border_color)
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(PinaraIcon::Search.sized(13.).text_color(primary))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .child(if ctx.references_symbol.is_empty() {
                            tr!("panels.editor_context.refs_title").to_string()
                        } else {
                            tr!(
                                "panels.editor_context.refs_title_for",
                                symbol = ctx.references_symbol
                            )
                        }),
                )
                .when(ctx.references_loading, |row| {
                    row.child(
                        Tag::info()
                            .xsmall()
                            .child(tr!("panels.editor_context.refs_loading_tag")),
                    )
                })
                .when(
                    !ctx.references_loading && !ctx.references_items.is_empty(),
                    |row| {
                        row.child(Tag::secondary().xsmall().child(tr!(
                            "panels.editor_context.refs_count",
                            count = ctx.references_items.len()
                        )))
                    },
                ),
        )
        .child(
            Button::new("references-clear")
                .ghost()
                .xsmall()
                .icon(PinaraIcon::Trash)
                .tooltip(tr!("panels.editor_context.refs_clear_tooltip"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.editor_context.references_items.clear();
                    this.editor_context.references_error = None;
                    this.editor_context.references_symbol.clear();
                    cx.notify();
                })),
        );

    let body: AnyElement = if ctx.references_loading {
        div()
            .flex_1()
            .p_4()
            .text_xs()
            .text_color(muted_fg)
            .child(tr!("panels.editor_context.refs_loading_body"))
            .into_any_element()
    } else if let Some(err) = ctx.references_error.as_ref() {
        div()
            .flex_1()
            .p_4()
            .text_xs()
            .text_color(danger)
            .child(err.clone())
            .into_any_element()
    } else if ctx.references_items.is_empty() {
        div()
            .flex_1()
            .p_4()
            .text_xs()
            .text_color(muted_fg)
            .child(tr!("panels.editor_context.refs_empty"))
            .into_any_element()
    } else {
        let rows = ctx.references_items.iter().enumerate().map(|(ix, item)| {
            let nav = LspDefinitionNavTarget {
                uri: item.uri.clone(),
                path: item.path.clone(),
                lsp_position: item.lsp_position,
                encoding: item.encoding,
            };
            let loc_text = format!(
                "{}:{}:{}",
                item.display_path, item.line_1based, item.col_1based
            );
            let preview = item.preview.clone();
            h_flex()
                .id(("ref-row", ix))
                .w_full()
                .px_3()
                .py_1()
                .gap_3()
                .items_center()
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.navigate_to_lsp_definition(nav.clone(), window, cx);
                }))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(primary)
                        .flex_shrink_0()
                        .child(loc_text),
                )
                .when(!preview.is_empty(), |row| {
                    row.child(
                        div()
                            .text_xs()
                            .text_color(muted_fg)
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(preview),
                    )
                })
                .into_any_element()
        });
        v_flex()
            .id("references-list-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .children(rows)
            .into_any_element()
    };

    v_flex()
        .size_full()
        .min_h_0()
        .child(header)
        .child(body)
        .into_any_element()
}

/// Centered modal listing all editor bookmarks (`列出书签`), with click-to-jump and removal.
#[inline(never)]
pub fn render_bookmarks_modal(
    wb: &PinaraWorkbench,
    _window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    if !wb.editor_context.bookmarks_modal_open {
        return None;
    }

    let theme = cx.theme();
    let bg = theme.popover;
    let border_color = theme.border;
    let fg = theme.foreground;
    let muted_fg = theme.muted_foreground;
    let hover_bg = theme.list_hover;
    let primary = theme.primary;
    let bookmarks = &wb.editor_context.bookmarks;

    let list_body: AnyElement = if bookmarks.is_empty() {
        div()
            .py_8()
            .px_4()
            .text_xs()
            .text_color(muted_fg)
            .child(tr!("panels.editor_context.bookmarks_empty"))
            .into_any_element()
    } else {
        let rows = bookmarks.iter().enumerate().map(|(ix, bm)| {
            let doc_id = bm.doc_id;
            let path = bm.path.clone();
            let line_1based = bm.line_1based;
            let loc = format!("{}:{}", bm.display_path, bm.line_1based);
            let preview = bm.preview.clone();
            h_flex()
                .id(("bookmark-row", ix))
                .w_full()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .justify_between()
                .rounded(px(5.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.jump_to_bookmark(doc_id, path.clone(), line_1based, window, cx);
                }))
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .child(PinaraIcon::Bookmark.sized(13.5).text_color(primary))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(fg)
                                .flex_shrink_0()
                                .child(loc),
                        )
                        .when(!preview.is_empty(), |row| {
                            row.child(
                                div()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(preview),
                            )
                        }),
                )
                .child(
                    Button::new(("bookmark-delete", ix))
                        .ghost()
                        .with_size(px(22.))
                        .icon(PinaraIcon::Close)
                        .tooltip(tr!("panels.editor_context.bookmark_remove_tooltip"))
                        .on_click(cx.listener(move |this, _, _window, cx| {
                            cx.stop_propagation();
                            this.remove_bookmark_by_index(ix, cx);
                        })),
                )
                .into_any_element()
        });
        v_flex()
            .id("bookmarks-modal-scroll")
            .max_h(px(360.))
            .overflow_y_scrollbar()
            .gap_0p5()
            .children(rows)
            .into_any_element()
    };

    Some(
        div()
            .id("pinara-bookmarks-modal-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui_kit::black().opacity(0.32))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.editor_context.bookmarks_modal_open = false;
                    cx.notify();
                }),
            )
            .child(
                v_flex()
                    .id("pinara-bookmarks-modal-card")
                    .w(px(560.))
                    .max_w(px(640.))
                    .rounded(px(10.))
                    .bg(bg)
                    .border_1()
                    .border_color(border_color)
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        h_flex()
                            .px_4()
                            .py_3()
                            .items_center()
                            .justify_between()
                            .border_b_1()
                            .border_color(border_color)
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(PinaraIcon::Bookmark.sized(15.).text_color(primary))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(fg)
                                            .child(tr!(
                                                "panels.editor_context.bookmarks_title",
                                                count = bookmarks.len()
                                            )),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .when(!bookmarks.is_empty(), |row| {
                                        row.child(
                                            Button::new("bookmarks-clear-all")
                                                .ghost()
                                                .xsmall()
                                                .icon(PinaraIcon::Trash)
                                                .label(tr!(
                                                    "panels.editor_context.bookmarks_clear_all"
                                                ))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.clear_all_bookmarks(cx);
                                                })),
                                        )
                                    })
                                    .child(
                                        Button::new("bookmarks-modal-close")
                                            .ghost()
                                            .with_size(px(24.))
                                            .icon(PinaraIcon::Close)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.editor_context.bookmarks_modal_open = false;
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    .child(div().p_2().child(list_body)),
            )
            .into_any_element(),
    )
}

/// Split modal showing `git log -L` history & diff hunks for the selected line range.
#[inline(never)]
pub fn render_selection_history_modal(
    wb: &PinaraWorkbench,
    _window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    if !wb.editor_context.history_modal_open {
        return None;
    }

    let theme = cx.theme();
    let bg = theme.popover;
    let border_color = theme.border;
    let fg = theme.foreground;
    let muted_fg = theme.muted_foreground;
    let hover_bg = theme.list_hover;
    let active_bg = theme.list_active;
    let primary = theme.primary;
    let success = theme.success;
    let danger = theme.danger;
    let mono = theme.mono_font_family.clone();

    let ctx = &wb.editor_context;
    let selected_ix = ctx
        .history_selected_ix
        .min(ctx.history_entries.len().saturating_sub(1));
    let selected_entry = ctx.history_entries.get(selected_ix);

    let content: AnyElement = if ctx.history_loading {
        div()
            .h(px(360.))
            .flex()
            .items_center()
            .justify_center()
            .text_xs()
            .text_color(muted_fg)
            .child(tr!("panels.editor_context.history_loading"))
            .into_any_element()
    } else if let Some(err) = ctx.history_error.as_ref() {
        div()
            .h(px(220.))
            .p_4()
            .text_xs()
            .text_color(danger)
            .child(err.clone())
            .into_any_element()
    } else if ctx.history_entries.is_empty() {
        div()
            .h(px(220.))
            .p_4()
            .text_xs()
            .text_color(muted_fg)
            .child(tr!("panels.editor_context.history_empty"))
            .into_any_element()
    } else {
        let commit_rows = ctx.history_entries.iter().enumerate().map(|(ix, entry)| {
            let is_sel = ix == selected_ix;
            v_flex()
                .id(("sel-hist-commit", ix))
                .w_full()
                .px_2p5()
                .py_1p5()
                .gap_0p5()
                .rounded(px(5.))
                .cursor_pointer()
                .when(is_sel, |el| el.bg(active_bg))
                .when(!is_sel, |el| el.hover(move |s| s.bg(hover_bg)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.editor_context.history_selected_ix = ix;
                    cx.notify();
                }))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(entry.subject.clone()),
                )
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_family(mono.clone())
                                .text_color(primary)
                                .child(entry.short_hash.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(muted_fg)
                                .child(format!("{} · {}", entry.author_name, entry.date_iso)),
                        ),
                )
                .into_any_element()
        });

        let diff_lines = selected_entry
            .map(|entry| {
                entry
                    .diff_text
                    .lines()
                    .take(400)
                    .enumerate()
                    .map(|(li, line)| {
                        let (color, row_bg) = if line.starts_with('+') && !line.starts_with("+++") {
                            (success, Some(success.opacity(0.10)))
                        } else if line.starts_with('-') && !line.starts_with("---") {
                            (danger, Some(danger.opacity(0.10)))
                        } else if line.starts_with("@@") {
                            (primary, Some(primary.opacity(0.08)))
                        } else if line.starts_with("diff ")
                            || line.starts_with("index ")
                            || line.starts_with("---")
                            || line.starts_with("+++")
                        {
                            (muted_fg, None)
                        } else {
                            (fg, None)
                        };
                        div()
                            .id(("sel-hist-diff-line", li))
                            .w_full()
                            .px_2()
                            .font_family(mono.clone())
                            .text_size(px(11.5))
                            .text_color(color)
                            .when_some(row_bg, |d, c| d.bg(c))
                            .whitespace_nowrap()
                            .child(line.to_string())
                            .into_any_element()
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        h_flex()
            .w_full()
            .h(px(420.))
            .min_h_0()
            .child(
                v_flex()
                    .id("sel-hist-commits-scroll")
                    .w(px(270.))
                    .flex_shrink_0()
                    .h_full()
                    .p_2()
                    .gap_0p5()
                    .border_r_1()
                    .border_color(border_color)
                    .overflow_y_scrollbar()
                    .children(commit_rows),
            )
            .child(
                v_flex()
                    .id("sel-hist-diff-scroll")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .py_2()
                    .overflow_y_scrollbar()
                    .children(diff_lines),
            )
            .into_any_element()
    };

    Some(
        div()
            .id("pinara-sel-history-modal-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui_kit::black().opacity(0.32))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.editor_context.history_modal_open = false;
                    cx.notify();
                }),
            )
            .child(
                v_flex()
                    .id("pinara-sel-history-modal-card")
                    .w(px(860.))
                    .max_w(px(960.))
                    .rounded(px(10.))
                    .bg(bg)
                    .border_1()
                    .border_color(border_color)
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        h_flex()
                            .px_4()
                            .py_3()
                            .items_center()
                            .justify_between()
                            .border_b_1()
                            .border_color(border_color)
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(PinaraIcon::History.sized(15.).text_color(primary))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(fg)
                                            .child(tr!(
                                                "panels.editor_context.history_title",
                                                target = ctx.history_title
                                            )),
                                    )
                                    .when(!ctx.history_entries.is_empty(), |row| {
                                        row.child(Tag::secondary().xsmall().child(tr!(
                                            "panels.editor_context.history_commit_count",
                                            count = ctx.history_entries.len()
                                        )))
                                    }),
                            )
                            .child(
                                Button::new("sel-history-modal-close")
                                    .ghost()
                                    .with_size(px(24.))
                                    .icon(PinaraIcon::Close)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.editor_context.history_modal_open = false;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(content),
            )
            .into_any_element(),
    )
}

/// Helper used by bookmark jump to safely open/focus a file or existing tab.
pub fn bookmark_column_unit() -> ColumnUnit {
    ColumnUnit::Display
}
