use gpui_kit::base::input::RopeExt as _;
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, HighlightStyle, InteractiveElement as _, IntoElement as _,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, StyledText, Window, div, px,
    uniform_list,
};
use pinara_core::tr;

use super::super::PinaraWorkbench;
use super::lines::MAX_LINES;

#[inline(never)]
pub(crate) fn render_matching_lines(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let count = wb.editor_bars.search.lines.rows.len();
    let document = wb.editor_bars.search.document;
    v_flex()
        .w_full()
        .bg(cx.theme().popover)
        .border_b_1()
        .border_color(cx.theme().border)
        .when(wb.editor_bars.search.lines.truncated, |view| {
            view.child(
                div()
                    .px_2p5()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("panels.editor_bars.lines_limited", limit = MAX_LINES)),
            )
        })
        .when(count == 0, |view| {
            view.child(
                div()
                    .px_2p5()
                    .py_1()
                    .text_xs()
                    .child(tr!("panels.editor_bars.no_matches")),
            )
        })
        .when(count > 0, |view| {
            view.child(
                uniform_list(
                    "find-matching-lines",
                    count,
                    cx.processor(move |wb, visible: std::ops::Range<usize>, _, cx| {
                        let search = &wb.editor_bars.search;
                        let Some(source) = &search.source else {
                            return Vec::new();
                        };
                        visible
                            .filter_map(|index| {
                                let row = search.lines.rows.get(index)?;
                                let matched = search.matches[row.first_match].clone();
                                let (text, highlights) = row.preview(source, &search.matches);
                                let style = HighlightStyle {
                                    background_color: Some(cx.theme().accent),
                                    ..Default::default()
                                };
                                Some(
                                    h_flex()
                                        .id(("find-matching-line", index))
                                        .h(px(24.))
                                        .w_full()
                                        .gap_2()
                                        .px_2p5()
                                        .text_sm()
                                        .overflow_hidden()
                                        .cursor_pointer()
                                        .hover(|row| row.bg(cx.theme().list_hover))
                                        .child(
                                            div()
                                                .w(px(54.))
                                                .flex_shrink_0()
                                                .text_color(cx.theme().muted_foreground)
                                                .child((row.line + 1).to_string()),
                                        )
                                        .child(StyledText::new(text).with_highlights(
                                            highlights.into_iter().map(|range| (range, style)),
                                        ))
                                        .on_click(cx.listener(move |wb, _, window, cx| {
                                            if wb.editor_bars.search.document == document
                                                && wb
                                                    .editor_bars
                                                    .search
                                                    .lines
                                                    .rows
                                                    .get(index)
                                                    .is_some_and(|row| {
                                                        wb.editor_bars
                                                            .search
                                                            .matches
                                                            .get(row.first_match)
                                                            == Some(&matched)
                                                    })
                                            {
                                                wb.select_matching_line(index, window, cx);
                                            }
                                        })),
                                )
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .h(px((count.min(7) * 24) as f32))
                .w_full(),
            )
        })
        .into_any_element()
}

impl PinaraWorkbench {
    pub(crate) fn toggle_matching_lines(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor_bars_are_composing(cx) || self.active_tab().is_none() {
            return;
        }
        if !self.editor_bars.find_open {
            self.open_editor_find_bar(false, window, cx);
        }
        self.editor_bars.search.lines.open = !self.editor_bars.search.lines.open;
        self.refresh_matching_lines();
        cx.notify();
    }

    pub(super) fn refresh_matching_lines(&mut self) {
        let search = &mut self.editor_bars.search;
        if let Some(source) = &search.source {
            search.lines.refresh(source, &search.matches);
        }
    }

    pub(super) fn select_matching_line(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editor_bars_are_composing(cx) || !self.editor_bars.find_open {
            return;
        }
        let search = &mut self.editor_bars.search;
        let Some(editor) = search.editor.as_ref() else {
            return;
        };
        if self.tab_strip.active_id() != search.document
            || search.source.as_ref() != Some(editor.read(cx).text())
        {
            return;
        }
        let Some(row) = search.lines.rows.get(index) else {
            return;
        };
        let source = search.source.as_ref().unwrap();
        let matched = &search.matches[row.first_match];
        let range = matched.start.max(source.line_start_offset(row.line))
            ..matched.end.min(source.line_end_offset(row.line));
        let editor = editor.clone();
        search.current = Some(row.first_match);
        self.refresh_editor_find_highlights(cx);
        editor.update(cx, |state, cx| {
            state.set_selected_range(range, cx);
            state.focus(window, cx);
        });
        cx.notify();
    }
}
