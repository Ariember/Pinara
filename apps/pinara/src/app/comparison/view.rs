use std::ops::Range;

use gpui_kit::component::Selectable as _;
use gpui_kit::{
    FontWeight, HighlightStyle, Hsla, Role, SharedString, StyledText, px, relative, uniform_list,
};
use pinara_markdown::{MarkdownTheme, SyntaxTheme, TokenKind};

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CellTone {
    Context,
    Removed,
    Added,
    EmptyGap,
}

struct DiffColors {
    fg: Hsla,
    muted: Hsla,
    border: Hsla,
    gutter_border: Hsla,
    primary: Hsla,
    hover_bg: Hsla,
    fold_bg: Hsla,
    ctx_gutter_bg: Hsla,
    empty_bg: Hsla,
    empty_gutter_bg: Hsla,
    del_bg: Hsla,
    del_selected_bg: Hsla,
    del_gutter_bg: Hsla,
    del_gutter_fg: Hsla,
    del_inline_bg: Hsla,
    add_bg: Hsla,
    add_selected_bg: Hsla,
    add_gutter_bg: Hsla,
    add_gutter_fg: Hsla,
    add_inline_bg: Hsla,
}

impl DiffColors {
    fn from_theme(theme: &gpui_kit::component::Theme) -> Self {
        let dark = theme.is_dark();
        let border = theme.border;
        Self {
            fg: theme.foreground,
            muted: theme.muted_foreground,
            border,
            gutter_border: border.opacity(if dark { 0.45 } else { 0.55 }),
            primary: theme.primary,
            hover_bg: theme.list_hover,
            fold_bg: theme.muted.opacity(if dark { 0.36 } else { 0.52 }),
            ctx_gutter_bg: theme.muted.opacity(if dark { 0.08 } else { 0.12 }),
            empty_bg: theme.muted.opacity(if dark { 0.14 } else { 0.20 }),
            empty_gutter_bg: theme.muted.opacity(if dark { 0.18 } else { 0.26 }),
            del_bg: theme.danger.opacity(if dark { 0.13 } else { 0.085 }),
            del_selected_bg: theme.danger.opacity(if dark { 0.19 } else { 0.13 }),
            del_gutter_bg: theme.danger.opacity(if dark { 0.22 } else { 0.145 }),
            del_gutter_fg: theme.danger.opacity(if dark { 0.92 } else { 0.86 }),
            del_inline_bg: theme.danger.opacity(if dark { 0.35 } else { 0.23 }),
            add_bg: theme.success.opacity(if dark { 0.13 } else { 0.085 }),
            add_selected_bg: theme.success.opacity(if dark { 0.19 } else { 0.13 }),
            add_gutter_bg: theme.success.opacity(if dark { 0.22 } else { 0.145 }),
            add_gutter_fg: theme.success.opacity(if dark { 0.92 } else { 0.86 }),
            add_inline_bg: theme.success.opacity(if dark { 0.35 } else { 0.23 }),
        }
    }
}

fn expand_tabs_and_map(raw: &str) -> (SharedString, Option<Vec<usize>>) {
    if !raw.contains('\t') {
        return (SharedString::from(raw.to_string()), None);
    }
    let mut expanded = String::with_capacity(raw.len() + 12);
    let mut byte_map = Vec::with_capacity(raw.len() + 1);
    for (idx, b) in raw.bytes().enumerate() {
        byte_map.push(expanded.len());
        if b == b'\t' {
            expanded.push_str("    ");
        } else {
            // Safe to slice original UTF-8 chunks at char boundaries below; push raw byte via char loop instead.
            let _ = idx;
        }
    }
    // Rebuild cleanly per UTF-8 char so multi-byte characters stay valid while filling exact byte offsets.
    expanded.clear();
    byte_map.clear();
    byte_map.resize(raw.len() + 1, 0);
    for (byte_idx, ch) in raw.char_indices() {
        let start_out = expanded.len();
        for slot in &mut byte_map[byte_idx..byte_idx + ch.len_utf8()] {
            *slot = start_out;
        }
        if ch == '\t' {
            expanded.push_str("    ");
        } else {
            expanded.push(ch);
        }
    }
    byte_map[raw.len()] = expanded.len();
    (SharedString::from(expanded), Some(byte_map))
}

fn map_range(range: &Range<usize>, raw_len: usize, map: Option<&[usize]>) -> Option<Range<usize>> {
    let s = range.start.min(raw_len);
    let e = range.end.min(raw_len);
    if s >= e {
        return None;
    }
    let mapped = match map {
        Some(m) => m[s]..m[e],
        None => s..e,
    };
    (mapped.start < mapped.end).then_some(mapped)
}

fn build_styled_code_line(
    raw: &str,
    syntax_spans: Option<&[(Range<usize>, TokenKind)]>,
    inline_spans: Option<&[Range<usize>]>,
    syntax_theme: &SyntaxTheme,
    inline_bg: Option<Hsla>,
) -> StyledText {
    let raw_len = raw.len();
    let (display, map) = expand_tabs_and_map(raw);
    let map_ref = map.as_deref();
    let text_str: &str = display.as_ref();

    let syn_mapped: Vec<(Range<usize>, HighlightStyle)> = syntax_spans
        .unwrap_or(&[])
        .iter()
        .filter_map(|(r, kind)| {
            let mr = map_range(r, raw_len, map_ref)?;
            (text_str.is_char_boundary(mr.start) && text_str.is_char_boundary(mr.end))
                .then(|| (mr, kind.highlight_style(syntax_theme)))
        })
        .collect();

    let inl_mapped: Vec<Range<usize>> = if inline_bg.is_some() {
        inline_spans
            .unwrap_or(&[])
            .iter()
            .filter_map(|r| {
                let mr = map_range(r, raw_len, map_ref)?;
                (text_str.is_char_boundary(mr.start) && text_str.is_char_boundary(mr.end))
                    .then_some(mr)
            })
            .collect()
    } else {
        Vec::new()
    };

    if syn_mapped.is_empty() && inl_mapped.is_empty() {
        return StyledText::new(display);
    }
    if inl_mapped.is_empty() {
        return StyledText::new(display).with_highlights(syn_mapped);
    }
    if syn_mapped.is_empty() {
        let style = HighlightStyle {
            background_color: inline_bg,
            ..Default::default()
        };
        return StyledText::new(display)
            .with_highlights(inl_mapped.into_iter().map(|r| (r, style)));
    }

    let mut cuts = Vec::with_capacity((syn_mapped.len() + inl_mapped.len()) * 2);
    for (r, _) in &syn_mapped {
        cuts.push(r.start);
        cuts.push(r.end);
    }
    for r in &inl_mapped {
        cuts.push(r.start);
        cuts.push(r.end);
    }
    cuts.sort_unstable();
    cuts.dedup();

    let mut merged: Vec<(Range<usize>, HighlightStyle)> = Vec::with_capacity(cuts.len());
    for pair in cuts.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if a >= b {
            continue;
        }
        let tok_style = syn_mapped
            .iter()
            .find_map(|(r, st)| (r.start <= a && b <= r.end).then_some(*st));
        let has_bg = inl_mapped.iter().any(|r| r.start <= a && b <= r.end);
        let combined = match (tok_style, has_bg) {
            (None, false) => continue,
            (Some(st), false) => st,
            (None, true) => HighlightStyle {
                background_color: inline_bg,
                ..Default::default()
            },
            (Some(mut st), true) => {
                st.background_color = inline_bg;
                st
            }
        };
        if let Some((last_r, last_st)) = merged.last_mut()
            && last_r.end == a
            && *last_st == combined
        {
            last_r.end = b;
        } else {
            merged.push((a..b, combined));
        }
    }

    StyledText::new(display).with_highlights(merged)
}

impl PinaraWorkbench {
    #[inline(never)]
    pub(in crate::app) fn render_comparison(
        &mut self,
        doc: DocumentId,
        editor: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.ensure_comparison(doc, cx);
        let can_step_file = self.can_step_git_diff_file(doc);
        let inline = self.settings_ui.config.diff_inline;
        let collapse = self.settings_ui.config.diff_collapse_unchanged;
        let ws_root = self.workspace_root_path().map(Path::to_path_buf);

        let tab = self.tabs.get_mut(&doc).unwrap();
        let is_git_diff = tab.git_diff.is_some();
        let is_git_comparison = is_git_diff || tab.comparison.git_worktree_root.is_some();
        let is_binary = tab.git_diff.as_ref().is_some_and(|d| d.is_binary);
        let left_missing = tab.comparison.left_missing;
        let right_missing = tab.comparison.right_missing;
        let openable_worktree_path = tab
            .git_diff
            .as_ref()
            .filter(|d| d.abs_path.is_file())
            .map(|d| d.abs_path.clone());
        let display_path = if let Some(git_diff) = &tab.git_diff {
            git_diff.display_path.clone()
        } else if !tab.meta.is_untitled {
            tab.comparison
                .git_worktree_root
                .as_deref()
                .or(ws_root.as_deref())
                .and_then(|root| tab.meta.path.strip_prefix(root).ok())
                .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|| tab.meta.display_name())
        } else {
            tab.meta.display_name()
        };

        let readonly = tab.is_readonly() || !tab.editor.entity().read(cx).is_editable();
        let is_dirty = tab.meta.is_dirty();
        let left_label = tab
            .comparison_label
            .clone()
            .unwrap_or_else(|| tr!("editor.comparison.snapshot").to_string());
        let right_label = if !is_git_diff && is_dirty {
            tr!("editor.comparison.buffer").to_string()
        } else {
            tab.comparison_right_label
                .clone()
                .unwrap_or_else(|| tr!("editor.comparison.buffer").to_string())
        };

        let state = &mut tab.comparison;
        let show_editor = !is_git_diff && state.show_editor;
        if state.presentation != Some((inline, collapse)) {
            let expanded = &state.expanded_sections;
            state.rows = Arc::new(state.result.as_ref().map_or_else(Vec::new, |result| {
                result.visible_rows_with_expanded(inline, collapse, expanded)
            }));
            state.presentation = Some((inline, collapse));
            if let Some(index) = state.selected
                && let Some(row) = state.rows.iter().position(|row| row.hunk == Some(index))
            {
                state.scroll.scroll_to_item(row, ScrollStrategy::Center);
            }
        }
        let pending = state.worker.is_some();
        let (count, added_lines, removed_lines) = state.result.as_ref().map_or((0, 0, 0), |r| {
            (r.hunks.len(), r.added_lines, r.removed_lines)
        });
        let has_result = state.result.is_some();
        let failure = state.failure;
        let selected = state.selected;
        let composing = tab.editor.is_composing(cx);

        let theme = cx.theme();
        let dark = theme.is_dark();
        let border = theme.border;
        let header_border = border.opacity(if dark { 0.65 } else { 0.78 });
        let muted = theme.muted_foreground;
        let fg = theme.foreground;
        let icon_fg = fg.opacity(if dark { 0.80 } else { 0.70 });
        let warning_fg = theme.warning;
        let add_fg = theme.success;
        let del_fg = theme.danger;
        let header_bg = theme.background;

        let failure_or_pending_text = if is_binary {
            None
        } else if let Some(fail) = failure {
            let msg = match fail {
                Failure::TooLarge => tr!("editor.comparison.limit").to_string(),
                Failure::Timeout => tr!("editor.comparison.timeout").to_string(),
                Failure::Cancelled | Failure::Worker => tr!("editor.comparison.failed").to_string(),
            };
            Some((msg, true))
        } else if pending {
            Some((tr!("editor.comparison.computing").to_string(), false))
        } else {
            None
        };

        let status_text = failure_or_pending_text
            .as_ref()
            .map_or_else(String::new, |(msg, _)| msg.clone());

        let stats_cluster = if let Some((ref msg, is_err)) = failure_or_pending_text {
            Some(
                div()
                    .flex_shrink_0()
                    .mr_1()
                    .text_xs()
                    .text_color(if is_err { warning_fg } else { muted })
                    .child(msg.clone())
                    .into_any_element(),
            )
        } else if has_result && !is_binary {
            let hunk_str = if count == 0 {
                "0 / 0".to_string()
            } else {
                format!("{} / {count}", selected.map_or(1, |idx| idx + 1))
            };
            Some(
                h_flex()
                    .flex_shrink_0()
                    .mr_1p5()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .child(div().text_color(muted).child(hunk_str))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(div().text_color(add_fg).child(format!("+{added_lines}")))
                            .child(div().text_color(del_fg).child(format!("-{removed_lines}"))),
                    )
                    .into_any_element(),
            )
        } else {
            None
        };

        let copy_path = tab
            .git_diff
            .as_ref()
            .map_or_else(|| display_path.clone(), |gd| gd.key.rel_path.clone());
        let can_open_file = !is_git_diff || openable_worktree_path.is_some();
        let open_file_tooltip = if is_git_diff && openable_worktree_path.is_none() {
            tr!("editor.comparison.open_file_missing")
        } else {
            tr!("editor.comparison.open_file_tooltip")
        };

        let toolbar_right = h_flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(2.))
            .children(stats_cluster)
            .child(
                Button::new(("comparison-open-file", doc.0))
                    .ghost()
                    .with_size(px(ui::ICON_BTN_COMPACT))
                    .icon(PinaraIcon::FileOpen.sized(13.5).text_color(icon_fg))
                    .tooltip(open_file_tooltip)
                    .disabled(!can_open_file)
                    .on_click(cx.listener(move |wb, _, window, cx| {
                        if let Some(ref target_path) = openable_worktree_path {
                            wb.open_permanent_pane_path(target_path.clone(), window, cx);
                        } else if !is_git_diff {
                            wb.promote_pane_preview(doc);
                            if let Some(tab) = wb.tabs.get_mut(&doc) {
                                tab.set_comparison(None);
                                let entity = tab.editor.entity().clone();
                                entity.update(cx, |state, cx| state.focus(window, cx));
                                cx.notify();
                            }
                        }
                    })),
            )
            .child(
                Button::new(("comparison-prev", doc.0))
                    .ghost()
                    .with_size(px(ui::ICON_BTN_COMPACT))
                    .icon(PinaraIcon::ChevronUp.sized(13.5).text_color(icon_fg))
                    .tooltip(tr!("editor.comparison.previous"))
                    .disabled(count == 0 || pending || composing || is_binary)
                    .on_click(cx.listener(move |wb, _, window, cx| {
                        wb.activate_tab(doc, window, cx);
                        wb.step_comparison(true, window, cx);
                    })),
            )
            .child(
                Button::new(("comparison-next", doc.0))
                    .ghost()
                    .with_size(px(ui::ICON_BTN_COMPACT))
                    .icon(PinaraIcon::ChevronDown.sized(13.5).text_color(icon_fg))
                    .tooltip(tr!("editor.comparison.next"))
                    .disabled(count == 0 || pending || composing || is_binary)
                    .on_click(cx.listener(move |wb, _, window, cx| {
                        wb.activate_tab(doc, window, cx);
                        wb.step_comparison(false, window, cx);
                    })),
            )
            .when(is_git_comparison, |bar| {
                bar.child(
                    Button::new(("comparison-prev-file", doc.0))
                        .ghost()
                        .with_size(px(ui::ICON_BTN_COMPACT))
                        .icon(PinaraIcon::ChevronLeft.sized(13.5).text_color(icon_fg))
                        .tooltip(tr!("editor.comparison.previous_file"))
                        .disabled(!can_step_file)
                        .on_click(cx.listener(move |wb, _, window, cx| {
                            wb.step_git_diff_file(doc, true, window, cx);
                        })),
                )
                .child(
                    Button::new(("comparison-next-file", doc.0))
                        .ghost()
                        .with_size(px(ui::ICON_BTN_COMPACT))
                        .icon(PinaraIcon::ChevronRight.sized(13.5).text_color(icon_fg))
                        .tooltip(tr!("editor.comparison.next_file"))
                        .disabled(!can_step_file)
                        .on_click(cx.listener(move |wb, _, window, cx| {
                            wb.step_git_diff_file(doc, false, window, cx);
                        })),
                )
            })
            .child(
                Button::new(("comparison-collapse", doc.0))
                    .ghost()
                    .with_size(px(ui::ICON_BTN_COMPACT))
                    .icon(PinaraIcon::DiffFold.sized(13.5).text_color(icon_fg))
                    .selected(!collapse && !is_binary)
                    .tooltip(if collapse {
                        tr!("editor.comparison.expand")
                    } else {
                        tr!("editor.comparison.collapse")
                    })
                    .disabled(is_binary)
                    .on_click(cx.listener(move |wb, _, window, cx| {
                        if let Some(tab) = wb.tabs.get_mut(&doc) {
                            tab.comparison.expanded_sections.clear();
                        }
                        wb.update_app_settings(
                            |settings| {
                                settings.diff_collapse_unchanged = !settings.diff_collapse_unchanged
                            },
                            window,
                            cx,
                        )
                    })),
            )
            .child(
                Button::new(("comparison-layout", doc.0))
                    .ghost()
                    .with_size(px(ui::ICON_BTN_COMPACT))
                    .icon(
                        (if inline {
                            PinaraIcon::DiffSplit
                        } else {
                            PinaraIcon::DiffUnified
                        })
                        .sized(13.5)
                        .text_color(icon_fg),
                    )
                    .tooltip(if inline {
                        tr!("editor.comparison.side")
                    } else {
                        tr!("editor.comparison.inline")
                    })
                    .disabled(is_binary)
                    .on_click(cx.listener(|wb, _, window, cx| {
                        wb.update_app_settings(
                            |settings| settings.diff_inline = !settings.diff_inline,
                            window,
                            cx,
                        )
                    })),
            )
            .when(!is_git_comparison, |bar| {
                bar.child(
                    Button::new(("comparison-restore", doc.0))
                        .ghost()
                        .with_size(px(ui::ICON_BTN_COMPACT))
                        .icon(PinaraIcon::Undo.sized(13.5).text_color(icon_fg))
                        .tooltip(tr!("editor.comparison.restore"))
                        .disabled(
                            selected.is_none() || count == 0 || pending || readonly || composing,
                        )
                        .on_click(cx.listener(move |wb, _, window, cx| {
                            wb.activate_tab(doc, window, cx);
                            wb.restore_comparison_hunk(window, cx);
                        })),
                )
                .child(
                    Button::new(("comparison-toggle-editor", doc.0))
                        .ghost()
                        .with_size(px(ui::ICON_BTN_COMPACT))
                        .icon(PinaraIcon::PanelBottom.sized(13.5).text_color(icon_fg))
                        .selected(show_editor)
                        .tooltip(tr!("editor.comparison.edit_below"))
                        .on_click(cx.listener(move |wb, _, window, cx| {
                            if let Some(tab) = wb.tabs.get_mut(&doc) {
                                let next = !tab.comparison.show_editor;
                                tab.comparison.show_editor = next;
                                if next {
                                    let entity = tab.editor.entity().clone();
                                    entity.update(cx, |state, cx| state.focus(window, cx));
                                }
                            }
                            cx.notify();
                        })),
                )
            })
            .child(
                Button::new(("comparison-copy-path", doc.0))
                    .ghost()
                    .with_size(px(ui::ICON_BTN_COMPACT))
                    .icon(PinaraIcon::CopyDoc.sized(13.5).text_color(icon_fg))
                    .tooltip(tr!("editor.comparison.copy_path"))
                    .on_click(cx.listener(move |wb, _, _, cx| {
                        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                            copy_path.clone(),
                        ));
                        wb.report_info(tr!("editor.comparison.copied_path", path = &copy_path));
                        cx.notify();
                    })),
            );

        let missing_badge = || {
            div()
                .flex_shrink_0()
                .text_xs()
                .text_color(muted)
                .child(format!("· {}", tr!("editor.comparison.file_missing")))
        };

        let header = if !inline && !is_binary {
            h_flex()
                .w_full()
                .h(px(32.))
                .items_center()
                .bg(header_bg)
                .border_b_1()
                .border_color(header_border)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .pl_3()
                        .pr_2()
                        .gap_1p5()
                        .items_center()
                        .overflow_hidden()
                        .child(PinaraIcon::Lock.sized(12.).text_color(muted))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(fg)
                                .child(left_label),
                        )
                        .when(left_missing, |row| row.child(missing_badge()))
                        .child(
                            div()
                                .ml_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(muted)
                                .child(display_path),
                        ),
                )
                .child(div().w(px(1.)).h_full().flex_shrink_0())
                .child(
                    h_flex()
                        .flex_1()
                        .h_full()
                        .pl_3()
                        .pr_2()
                        .gap_2()
                        .items_center()
                        .justify_between()
                        .child(
                            h_flex()
                                .min_w_0()
                                .max_w(px(180.))
                                .gap_1p5()
                                .items_center()
                                .overflow_hidden()
                                .when(is_git_diff, |row| {
                                    row.child(PinaraIcon::Lock.sized(12.).text_color(muted))
                                })
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .text_color(fg)
                                        .child(right_label),
                                )
                                .when(right_missing, |row| row.child(missing_badge())),
                        )
                        .child(toolbar_right),
                )
        } else {
            h_flex()
                .w_full()
                .h(px(32.))
                .pl_3()
                .pr_2()
                .gap_2()
                .items_center()
                .justify_between()
                .bg(header_bg)
                .border_b_1()
                .border_color(header_border)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1p5()
                        .items_center()
                        .overflow_hidden()
                        .child(PinaraIcon::Lock.sized(12.).text_color(muted))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(fg)
                                .child(left_label),
                        )
                        .when(left_missing, |row| row.child(missing_badge()))
                        .child(div().flex_shrink_0().text_xs().text_color(muted).child("→"))
                        .when(is_git_diff, |row| {
                            row.child(PinaraIcon::Lock.sized(12.).text_color(muted))
                        })
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(fg)
                                .child(right_label),
                        )
                        .when(right_missing, |row| row.child(missing_badge()))
                        .child(
                            div()
                                .ml_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(muted)
                                .child(display_path),
                        ),
                )
                .child(toolbar_right)
        };

        let body = if is_binary {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .text_color(muted)
                .child(PinaraIcon::FileBinary.sized(24.).text_color(muted))
                .child(
                    div()
                        .text_sm()
                        .child(tr!("editor.comparison.binary_unsupported")),
                )
                .into_any_element()
        } else if failure.is_some() {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .px_4()
                .text_sm()
                .text_color(warning_fg)
                .child(status_text)
                .into_any_element()
        } else if !has_result && pending {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(muted)
                .child(tr!("editor.comparison.computing"))
                .into_any_element()
        } else {
            self.comparison_rows(doc, inline, cx)
        };

        let root = v_flex()
            .id(("comparison-view", doc.0))
            .size_full()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .bg(header_bg)
            .child(header);

        if show_editor {
            root.child(
                div()
                    .h(relative(0.46))
                    .min_h(px(96.))
                    .w_full()
                    .overflow_hidden()
                    .child(body),
            )
            .child(
                h_flex()
                    .h(px(24.))
                    .px_3()
                    .items_center()
                    .bg(header_bg)
                    .border_t_1()
                    .border_b_1()
                    .border_color(header_border)
                    .text_size(px(11.))
                    .text_color(muted)
                    .child(tr!("editor.comparison.edit_below")),
            )
            .child(div().flex_1().min_h_0().w_full().child(editor))
            .into_any_element()
        } else {
            root.child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(body),
            )
            .into_any_element()
        }
    }

    fn comparison_rows(&self, doc: DocumentId, inline: bool, cx: &mut Context<Self>) -> AnyElement {
        let state = &self.tabs[&doc].comparison;
        let Some(result) = state.result.clone() else {
            return div().into_any_element();
        };
        if state.rows.is_empty() {
            let muted = cx.theme().muted_foreground;
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(muted)
                .child(tr!("editor.comparison.equal"))
                .into_any_element();
        }
        let rows = state.rows.clone();
        let syntax = state.syntax.clone();
        let selected = state.selected;
        let key = state.key;
        let left_missing = state.left_missing;
        let right_missing = state.right_missing;
        let colors = DiffColors::from_theme(cx.theme());
        let syntax_theme = if cx.theme().is_dark() {
            MarkdownTheme::dark().syntax
        } else {
            MarkdownTheme::light().syntax
        };
        let cfg = &self.settings_ui.config;
        let font = crate::ui::resolved_editor_font_family(cfg);
        let font_px = cfg.editor_font_size.clamp(
            pinara_core::MIN_EDITOR_FONT_SIZE,
            pinara_core::MAX_EDITOR_FONT_SIZE,
        ) as f32
            * f32::from(cfg.ui_zoom_percent)
            / 100.;
        let row_h = (font_px * 1.62).round().max(22.);
        let gutter_font_px = (font_px - 1.5).max(10.5);
        let row_id = SharedString::from(format!("comparison-row-{}", doc.0));

        uniform_list(
            ("comparison-lines", doc.0),
            rows.len(),
            cx.processor(move |_wb, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|index| {
                        let row = &rows[index];
                        let hunk = row.hunk;
                        let is_selected = hunk.is_some() && hunk == selected;

                        if row.hidden > 0 {
                            let section_start = row.section_start;
                            let gutter_w = if inline { px(102.) } else { px(62.) };
                            return h_flex()
                                .id(SharedString::from(format!("{row_id}-{index}")))
                                .test_support()
                                .role(Role::ListItem)
                                .h(px(24.))
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .bg(colors.fold_bg)
                                .cursor_pointer()
                                .hover(move |s| s.bg(colors.hover_bg))
                                .on_click(cx.listener(move |wb, _, _, cx| {
                                    wb.expand_comparison_section(doc, section_start, cx);
                                }))
                                .child(
                                    h_flex()
                                        .w(gutter_w)
                                        .h_full()
                                        .flex_shrink_0()
                                        .items_center()
                                        .justify_center()
                                        .border_r_1()
                                        .border_color(colors.gutter_border)
                                        .child(
                                            PinaraIcon::ChevronsUpDown
                                                .sized(12.)
                                                .text_color(colors.muted),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .px_3()
                                        .gap_2()
                                        .items_center()
                                        .text_size(px(11.5))
                                        .text_color(colors.muted)
                                        .child(tr!("editor.comparison.hidden", count = row.hidden)),
                                )
                                .into_any_element();
                        }

                        let old = row.old.map(|line| {
                            (
                                line,
                                line + 1,
                                result.old[result.old_lines[line].clone()]
                                    .trim_end_matches(['\r', '\n']),
                            )
                        });
                        let new = row.new.map(|line| {
                            (
                                line,
                                line + 1,
                                result.new[result.new_lines[line].clone()]
                                    .trim_end_matches(['\r', '\n']),
                            )
                        });

                        let line = h_flex()
                            .id(SharedString::from(format!("{row_id}-{index}")))
                            .test_support()
                            .role(Role::ListItem)
                            .aria_selected(is_selected)
                            .relative()
                            .h(px(row_h))
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .font_family(font.clone())
                            .text_size(px(font_px))
                            .when(hunk.is_some(), |row| row.cursor_pointer())
                            .on_click(cx.listener(move |wb, _, window, cx| {
                                if let Some(hunk) = hunk
                                    && wb
                                        .tabs
                                        .get(&doc)
                                        .is_some_and(|tab| tab.comparison.key == key)
                                {
                                    wb.select_comparison_hunk(doc, hunk, window, cx);
                                }
                            }));

                        let render_side_cell =
                            |value: Option<(usize, usize, &str)>, tone: CellTone, is_old: bool| {
                                let side_missing =
                                    if is_old { left_missing } else { right_missing };
                                if side_missing && value.is_none() {
                                    return div().flex_1().min_w_0().h_full();
                                }
                                let (cell_bg, gutter_bg, gutter_fg, sign, inline_bg) = match tone {
                                    CellTone::Context => (
                                        None,
                                        colors.ctx_gutter_bg,
                                        colors.muted.opacity(0.78),
                                        " ",
                                        None,
                                    ),
                                    CellTone::Removed => (
                                        Some(if is_selected {
                                            colors.del_selected_bg
                                        } else {
                                            colors.del_bg
                                        }),
                                        colors.del_gutter_bg,
                                        colors.del_gutter_fg,
                                        "−",
                                        Some(colors.del_inline_bg),
                                    ),
                                    CellTone::Added => (
                                        Some(if is_selected {
                                            colors.add_selected_bg
                                        } else {
                                            colors.add_bg
                                        }),
                                        colors.add_gutter_bg,
                                        colors.add_gutter_fg,
                                        "+",
                                        Some(colors.add_inline_bg),
                                    ),
                                    CellTone::EmptyGap => (
                                        Some(colors.empty_bg),
                                        colors.empty_gutter_bg,
                                        colors.muted.opacity(0.4),
                                        " ",
                                        None,
                                    ),
                                };

                                let code_el = if let Some((line_idx, _, text)) = value {
                                    let syn_spans = syntax.as_ref().and_then(|syn| {
                                        if is_old {
                                            syn.old.get(line_idx).map(Vec::as_slice)
                                        } else {
                                            syn.new.get(line_idx).map(Vec::as_slice)
                                        }
                                    });
                                    let inl_spans = if is_old {
                                        result.old_inline.get(&line_idx).map(Vec::as_slice)
                                    } else {
                                        result.new_inline.get(&line_idx).map(Vec::as_slice)
                                    };
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .pl(px(10.))
                                        .pr_2()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_color(colors.fg)
                                        .child(build_styled_code_line(
                                            text,
                                            syn_spans,
                                            inl_spans,
                                            &syntax_theme,
                                            inline_bg,
                                        ))
                                } else {
                                    div().flex_1().min_w_0()
                                };

                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .items_center()
                                    .overflow_hidden()
                                    .when_some(cell_bg, |el, bg| el.bg(bg))
                                    .child(
                                        h_flex()
                                            .w(px(62.))
                                            .h_full()
                                            .flex_shrink_0()
                                            .items_center()
                                            .bg(gutter_bg)
                                            .border_r_1()
                                            .border_color(colors.gutter_border)
                                            .text_size(px(gutter_font_px))
                                            .text_color(gutter_fg)
                                            .child(
                                                h_flex().w(px(44.)).pr(px(6.)).justify_end().child(
                                                    value
                                                        .map_or_else(String::new, |(_, num, _)| {
                                                            num.to_string()
                                                        }),
                                                ),
                                            )
                                            .child(
                                                h_flex()
                                                    .w(px(18.))
                                                    .justify_center()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(if value.is_some() { sign } else { "" }),
                                            ),
                                    )
                                    .child(code_el)
                            };

                        let row_el = if inline {
                            let (tone, is_old, active_val) = if hunk.is_none() {
                                (CellTone::Context, false, new.or(old))
                            } else if old.is_some() {
                                (CellTone::Removed, true, old)
                            } else {
                                (CellTone::Added, false, new)
                            };
                            let (cell_bg, gutter_bg, gutter_fg, sign, inline_bg) = match tone {
                                CellTone::Context => (
                                    None,
                                    colors.ctx_gutter_bg,
                                    colors.muted.opacity(0.78),
                                    " ",
                                    None,
                                ),
                                CellTone::Removed => (
                                    Some(if is_selected {
                                        colors.del_selected_bg
                                    } else {
                                        colors.del_bg
                                    }),
                                    colors.del_gutter_bg,
                                    colors.del_gutter_fg,
                                    "−",
                                    Some(colors.del_inline_bg),
                                ),
                                CellTone::Added | CellTone::EmptyGap => (
                                    Some(if is_selected {
                                        colors.add_selected_bg
                                    } else {
                                        colors.add_bg
                                    }),
                                    colors.add_gutter_bg,
                                    colors.add_gutter_fg,
                                    "+",
                                    Some(colors.add_inline_bg),
                                ),
                            };
                            let code_el = if let Some((line_idx, _, text)) = active_val {
                                let syn_spans = syntax.as_ref().and_then(|syn| {
                                    if is_old {
                                        syn.old.get(line_idx).map(Vec::as_slice)
                                    } else {
                                        syn.new.get(line_idx).map(Vec::as_slice)
                                    }
                                });
                                let inl_spans = if is_old {
                                    result.old_inline.get(&line_idx).map(Vec::as_slice)
                                } else {
                                    result.new_inline.get(&line_idx).map(Vec::as_slice)
                                };
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .pl(px(10.))
                                    .pr_2()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_color(colors.fg)
                                    .child(build_styled_code_line(
                                        text,
                                        syn_spans,
                                        inl_spans,
                                        &syntax_theme,
                                        inline_bg,
                                    ))
                            } else {
                                div().flex_1().min_w_0()
                            };

                            line.when_some(cell_bg, |el, bg| el.bg(bg))
                                .child(
                                    h_flex()
                                        .w(px(102.))
                                        .h_full()
                                        .flex_shrink_0()
                                        .items_center()
                                        .bg(gutter_bg)
                                        .border_r_1()
                                        .border_color(colors.gutter_border)
                                        .text_size(px(gutter_font_px))
                                        .text_color(gutter_fg)
                                        .child(h_flex().w(px(42.)).pr(px(5.)).justify_end().child(
                                            old.map_or_else(String::new, |(_, n, _)| n.to_string()),
                                        ))
                                        .child(h_flex().w(px(42.)).pr(px(5.)).justify_end().child(
                                            new.map_or_else(String::new, |(_, n, _)| n.to_string()),
                                        ))
                                        .child(
                                            h_flex()
                                                .w(px(18.))
                                                .justify_center()
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(sign),
                                        ),
                                )
                                .child(code_el)
                        } else {
                            let left_tone = if hunk.is_none() {
                                CellTone::Context
                            } else if old.is_some() {
                                CellTone::Removed
                            } else {
                                CellTone::EmptyGap
                            };
                            let right_tone = if hunk.is_none() {
                                CellTone::Context
                            } else if new.is_some() {
                                CellTone::Added
                            } else {
                                CellTone::EmptyGap
                            };
                            line.child(render_side_cell(old, left_tone, true))
                                .child(div().w(px(1.)).h_full().flex_shrink_0().bg(colors.border))
                                .child(render_side_cell(new, right_tone, false))
                        };

                        row_el
                            .when(is_selected, |row| {
                                row.child(
                                    div()
                                        .absolute()
                                        .left_0()
                                        .top_0()
                                        .bottom_0()
                                        .w(px(2.5))
                                        .bg(colors.primary),
                                )
                            })
                            .into_any_element()
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&state.scroll)
        .size_full()
        .into_any_element()
    }
}
