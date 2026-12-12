use gpui_kit::component::{
    ActiveTheme as _, h_flex,
    scroll::{ScrollableElement as _, ScrollbarAxis},
    v_flex,
};
use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ListHorizontalSizingBehavior,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Window, div, px,
    uniform_list,
};
use pinara_core::tr;

use super::{PreviewBody, parser::Stop};

pub(super) fn cell_text(text: &str) -> String {
    // Bound text shaping even when several visible rows contain maximum-length fields.
    let (text, suffix) = text
        .char_indices()
        .nth(64)
        .map_or((text, ""), |(end, _)| (&text[..end], "…"));
    let mut text = text
        .replace("\r\n", " ↵ ")
        .replace(['\r', '\n'], " ↵ ")
        .replace('\t', " ⇥ ");
    text.push_str(suffix);
    text
}

impl Render for PreviewBody {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let composing = self.editor.read(cx).is_composing();
        if self.table.is_none() && self.parsing.is_none() && !composing {
            self.start_parse(cx);
        }
        let border = cx.theme().border;
        let muted = cx.theme().muted_foreground;
        let mut content = v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(
                div()
                    .px_2()
                    .py_1()
                    .text_sm()
                    .text_color(muted)
                    .child(tr!("editor.delimited.hint")),
            );
        let Some(table) = self.table.clone() else {
            return content
                .child(div().px_2().text_sm().child(if composing {
                    tr!("editor.delimited.composing")
                } else {
                    tr!("editor.delimited.loading")
                }))
                .into_any_element();
        };
        if let Some((reason, line)) = table.stopped {
            let message = match reason {
                Stop::Limit => tr!("editor.delimited.limit", line = line + 1),
                Stop::Invalid => tr!("editor.delimited.invalid", line = line + 1),
                Stop::Timeout => tr!("editor.delimited.timeout", line = line + 1),
                Stop::Cancelled => tr!("editor.delimited.loading").to_owned(),
            };
            content = content.child(div().px_2().py_1().text_sm().child(message));
        }
        if table.rows.is_empty() {
            return content
                .child(div().px_2().text_sm().child(tr!("editor.delimited.empty")))
                .into_any_element();
        }
        let widths: Vec<f32> = table
            .widths
            .iter()
            .map(|width| ((*width as f32) * 9. + 16.).max(80.))
            .collect();
        let total_width = 64. + widths.iter().sum::<f32>();
        let generation = self.generation;
        let font = cx.theme().mono_font_family.clone();
        let hover = cx.theme().list_hover;
        let list = uniform_list(
            ("delimited-records", self.key.0.0),
            table.rows.len(),
            cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|index| {
                        let row = &table.rows[index];
                        h_flex()
                            .id(("delimited-record", index))
                            .h(px(24.))
                            .w(px(total_width))
                            .flex_shrink_0()
                            .text_size(px(13.))
                            .font_family(font.clone())
                            .border_b_1()
                            .border_color(border)
                            .cursor_pointer()
                            .hover(|style| style.bg(hover))
                            .on_click(cx.listener(move |body, _, window, cx| {
                                body.navigate(generation, index, window, cx);
                            }))
                            .child(
                                div()
                                    .w(px(64.))
                                    .flex_shrink_0()
                                    .px_2()
                                    .text_color(muted)
                                    .child((row.source_line + 1).to_string()),
                            )
                            .children(widths.iter().enumerate().map(|(column, width)| {
                                let value = row
                                    .fields
                                    .get(column)
                                    .map(|text| cell_text(text))
                                    .unwrap_or_default();
                                div()
                                    .w(px(*width))
                                    .flex_shrink_0()
                                    .px_2()
                                    .truncate()
                                    .border_l_1()
                                    .border_color(border)
                                    .child(value)
                            }))
                            .into_any_element()
                    })
                    .collect()
            }),
        )
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .track_scroll(&self.scroll)
        .size_full();
        content
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(list)
                    .scrollbar(&self.scroll, ScrollbarAxis::Both),
            )
            .into_any_element()
    }
}
