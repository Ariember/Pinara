use super::*;
use gpui_kit::{Role, uniform_list};

impl PinaraWorkbench {
    #[inline(never)]
    pub(in crate::app) fn render_comparison(
        &mut self,
        doc: DocumentId,
        editor: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.ensure_comparison(doc, cx);
        let inline = self.settings_ui.config.diff_inline;
        let collapse = self.settings_ui.config.diff_collapse_unchanged;
        let tab = self.tabs.get_mut(&doc).unwrap();
        let readonly = tab.is_readonly() || !tab.editor.entity().read(cx).is_editable();
        let state = &mut tab.comparison;
        if state.presentation != Some((inline, collapse)) {
            state.rows = Arc::new(
                state
                    .result
                    .as_ref()
                    .map_or_else(Vec::new, |result| result.visible_rows(inline, collapse)),
            );
            state.presentation = Some((inline, collapse));
            if let Some(index) = state.selected
                && let Some(row) = state.rows.iter().position(|row| row.hunk == Some(index))
            {
                state.scroll.scroll_to_item(row, ScrollStrategy::Center);
            }
        }
        let pending = state.worker.is_some();
        let count = state.result.as_ref().map_or(0, |result| result.hunks.len());
        let selected = state.selected;
        let composing = tab.editor.is_composing(cx);
        let status = if let Some(failure) = state.failure {
            match failure {
                Failure::TooLarge => tr!("editor.comparison.limit").to_string(),
                Failure::Timeout => tr!("editor.comparison.timeout").to_string(),
                Failure::Cancelled | Failure::Worker => tr!("editor.comparison.failed").to_string(),
            }
        } else if pending {
            tr!("editor.comparison.computing").to_string()
        } else if count == 0 {
            tr!("editor.comparison.equal").to_string()
        } else {
            tr!(
                "editor.comparison.position",
                current = selected.map_or(0, |index| index + 1),
                total = count
            )
        };
        let label = tab
            .comparison_label
            .clone()
            .unwrap_or_else(|| tr!("editor.comparison.snapshot").to_string());
        let toolbar = h_flex()
            .w_full()
            .gap_1()
            .px_2()
            .py_1()
            .flex_wrap()
            .child(
                Button::new(("comparison-layout", doc.0))
                    .small()
                    .ghost()
                    .label(if inline {
                        tr!("editor.comparison.side")
                    } else {
                        tr!("editor.comparison.inline")
                    })
                    .on_click(cx.listener(|wb, _, window, cx| {
                        wb.update_app_settings(
                            |settings| settings.diff_inline = !settings.diff_inline,
                            window,
                            cx,
                        )
                    })),
            )
            .child(
                Button::new(("comparison-collapse", doc.0))
                    .small()
                    .ghost()
                    .label(if collapse {
                        tr!("editor.comparison.expand")
                    } else {
                        tr!("editor.comparison.collapse")
                    })
                    .on_click(cx.listener(|wb, _, window, cx| {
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
                Button::new(("comparison-prev", doc.0))
                    .small()
                    .ghost()
                    .label(tr!("editor.comparison.previous"))
                    .disabled(count == 0 || pending || composing)
                    .on_click(cx.listener(move |wb, _, window, cx| {
                        wb.activate_tab(doc, window, cx);
                        wb.step_comparison(true, window, cx);
                    })),
            )
            .child(
                Button::new(("comparison-next", doc.0))
                    .small()
                    .ghost()
                    .label(tr!("editor.comparison.next"))
                    .disabled(count == 0 || pending || composing)
                    .on_click(cx.listener(move |wb, _, window, cx| {
                        wb.activate_tab(doc, window, cx);
                        wb.step_comparison(false, window, cx);
                    })),
            )
            .child(
                Button::new(("comparison-restore", doc.0))
                    .small()
                    .ghost()
                    .label(tr!("editor.comparison.restore"))
                    .disabled(selected.is_none() || count == 0 || pending || readonly || composing)
                    .on_click(cx.listener(move |wb, _, window, cx| {
                        wb.activate_tab(doc, window, cx);
                        wb.restore_comparison_hunk(window, cx);
                    })),
            );
        let body = self.comparison_rows(doc, inline, cx);
        v_flex()
            .size_full()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .child(toolbar)
            .child(
                div()
                    .px_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(status),
            )
            .child(
                h_flex()
                    .px_2()
                    .gap_2()
                    .text_xs()
                    .child(div().flex_1().truncate().child(label))
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .child(tr!("editor.comparison.buffer")),
                    ),
            )
            .child(
                div()
                    .h(relative(0.42))
                    .min_h(px(60.))
                    .w_full()
                    .overflow_hidden()
                    .child(body),
            )
            .child(
                div()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .px_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("editor.comparison.edit_below")),
            )
            .child(div().flex_1().min_h_0().w_full().child(editor))
            .into_any_element()
    }

    fn comparison_rows(&self, doc: DocumentId, inline: bool, cx: &mut Context<Self>) -> AnyElement {
        let state = &self.tabs[&doc].comparison;
        let Some(result) = state.result.clone() else {
            return div().into_any_element();
        };
        let rows = state.rows.clone();
        let selected = state.selected;
        let key = state.key;
        let accent = cx.theme().list_active;
        let muted = cx.theme().muted_foreground;
        let foreground = cx.theme().foreground;
        let border = cx.theme().border;
        let font = crate::ui::resolved_editor_font_family(&self.settings_ui.config);
        let row_id = SharedString::from(format!("comparison-row-{}", doc.0));
        uniform_list(
            ("comparison-lines", doc.0),
            rows.len(),
            cx.processor(move |_wb, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|index| {
                        let row = &rows[index];
                        let hunk = row.hunk;
                        let old = row.old.map(|line| {
                            (
                                line + 1,
                                result.old[result.old_lines[line].clone()]
                                    .trim_end_matches(['\r', '\n']),
                            )
                        });
                        let new = row.new.map(|line| {
                            (
                                line + 1,
                                result.new[result.new_lines[line].clone()]
                                    .trim_end_matches(['\r', '\n']),
                            )
                        });
                        let line = h_flex()
                            .id(SharedString::from(format!("{row_id}-{index}")))
                            .test_support()
                            .role(Role::ListItem)
                            .aria_selected(hunk.is_some() && hunk == selected)
                            .h(px(22.))
                            .w_full()
                            .min_w_0()
                            .font_family(font.clone())
                            .text_sm()
                            .when(hunk.is_some() && hunk == selected, |row| row.bg(accent))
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
                        if row.hidden > 0 {
                            return line
                                .text_color(muted)
                                .px_2()
                                .child(tr!("editor.comparison.hidden", count = row.hidden))
                                .into_any_element();
                        }
                        let cell = |value: Option<(usize, &str)>, sign: &'static str| {
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .gap_2()
                                .px_2()
                                .child(div().w(px(56.)).flex_shrink_0().text_color(muted).child(
                                    value.map_or_else(String::new, |(line, _)| {
                                        format!("{sign}{line}")
                                    }),
                                ))
                                .child(div().min_w_0().truncate().text_color(foreground).child(
                                    value.map_or_else(String::new, |(_, text)| text.to_string()),
                                ))
                        };
                        if inline {
                            let sign = if hunk.is_none() {
                                " "
                            } else if old.is_some() {
                                "−"
                            } else {
                                "+"
                            };
                            line.child(cell(new.or(old), sign)).into_any_element()
                        } else {
                            line.child(cell(old, if hunk.is_some() { "−" } else { " " }))
                                .child(div().w(px(1.)).h_full().bg(border))
                                .child(cell(new, if hunk.is_some() { "+" } else { " " }))
                                .into_any_element()
                        }
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&state.scroll)
        .size_full()
        .into_any_element()
    }
}
