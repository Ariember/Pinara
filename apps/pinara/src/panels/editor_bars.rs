//! Current-document search and line navigation, using the native text inputs and editor.

use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Escape, Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Styled as _, Subscription, Window, div, px,
};
use pinara_core::tr;

use crate::app::PinaraWorkbench;
use crate::app::find::{FindState, KeywordHighlight, render_matching_lines};
use crate::icons::PinaraIcon;
use crate::motion;

pub struct EditorBarsState {
    pub find_open: bool,
    pub replace_open: bool,
    pub case_insensitive: bool,
    pub find_input: Entity<InputState>,
    pub replace_input: Entity<InputState>,
    pub(crate) search: FindState,
    pub(crate) keyword: KeywordHighlight,
    pub goto_open: bool,
    pub goto_input: Entity<InputState>,
    pub goto_invalid: bool,
}

impl EditorBarsState {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<PinaraWorkbench>,
    ) -> (Self, Vec<Subscription>) {
        let find_input = cx.new(|cx| {
            crate::language::input(window, cx, || tr!("panels.editor_bars.find_placeholder"))
        });
        let replace_input = cx.new(|cx| {
            crate::language::input(window, cx, || tr!("panels.editor_bars.replace_placeholder"))
        });
        let goto_input = cx.new(|cx| {
            crate::language::input(window, cx, || tr!("panels.editor_bars.goto_placeholder"))
        });

        let sub_find = cx.subscribe_in(&find_input, window, |wb, input, event, window, cx| {
            if input.read(cx).is_composing() {
                return;
            }
            match event {
                InputEvent::Change => wb.sync_editor_find_query(cx),
                InputEvent::PressEnter { shift: true, .. } => wb.editor_find_previous(window, cx),
                InputEvent::PressEnter { .. } => wb.editor_find_next(window, cx),
                _ => {}
            }
        });
        let sub_replace =
            cx.subscribe_in(&replace_input, window, |wb, input, event, window, cx| {
                if input.read(cx).is_composing() {
                    return;
                }
                match event {
                    InputEvent::PressEnter {
                        secondary: true, ..
                    } => {}
                    InputEvent::PressEnter { shift: true, .. } => {
                        wb.editor_find_previous(window, cx)
                    }
                    InputEvent::PressEnter { .. } => wb.editor_replace_current(window, cx),
                    _ => {}
                }
            });
        let sub_goto = cx.subscribe_in(&goto_input, window, |wb, input, event, window, cx| {
            if input.read(cx).is_composing() {
                return;
            }
            match event {
                InputEvent::PressEnter { .. } => wb.submit_goto_line(window, cx),
                InputEvent::Change => {
                    let value = input.read(cx).value();
                    wb.editor_bars.goto_invalid =
                        !value.is_empty() && parse_goto_line_spec(&value).is_none();
                    cx.notify();
                }
                _ => {}
            }
        });
        let sub_active = cx.observe_self(|wb, cx| wb.sync_editor_find_on_active_tab_changed(cx));

        (
            Self {
                find_open: false,
                replace_open: false,
                case_insensitive: true,
                find_input,
                replace_input,
                search: FindState::default(),
                keyword: KeywordHighlight::default(),
                goto_open: false,
                goto_input,
                goto_invalid: false,
            },
            vec![sub_find, sub_replace, sub_goto, sub_active],
        )
    }
}

/// Parse one-based line and optional Unicode character column, retaining zero-to-one clamping.
pub fn parse_goto_line_spec(input: &str) -> Option<(u32, Option<u32>)> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((line_s, col_s)) = trimmed.split_once(':') {
        let line: u32 = line_s.trim().parse().ok()?;
        let col = if col_s.trim().is_empty() {
            None
        } else {
            Some(col_s.trim().parse::<u32>().ok()?)
        };
        Some((line.max(1), col.map(|column| column.max(1))))
    } else {
        Some((trimmed.parse::<u32>().ok()?.max(1), None))
    }
}

#[inline(never)]
pub fn render_editor_overlay_bars(
    wb: &PinaraWorkbench,
    window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    let find_bar = motion::collapsible_reveal(
        "editor-find-bar",
        wb.editor_bars.find_open,
        window,
        cx,
        |window, cx| render_find_bar(wb, window, cx),
    );
    let replace_bar = motion::collapsible_reveal(
        "editor-replace-row",
        wb.editor_bars.find_open && wb.editor_bars.replace_open,
        window,
        cx,
        |_, cx| render_replace_bar(wb, cx),
    );
    let goto_bar = motion::collapsible_reveal(
        "editor-goto-bar",
        wb.editor_bars.goto_open,
        window,
        cx,
        |_, cx| render_goto_bar(wb, cx),
    );
    if find_bar.is_none() && replace_bar.is_none() && goto_bar.is_none() {
        return None;
    }

    Some(
        v_flex()
            .w_full()
            .flex_shrink_0()
            .capture_key_down(cx.listener(PinaraWorkbench::handle_editor_bar_key_down))
            .capture_action(cx.listener(|wb, _: &Escape, window, cx| {
                // GPUI's Escape clears composition before bubbling to the workbench.
                wb.close_editor_bars(window, cx);
                cx.stop_propagation();
            }))
            .children(find_bar)
            .children(replace_bar)
            .when(
                wb.editor_bars.find_open && wb.editor_bars.search.lines.open,
                |bars| bars.child(render_matching_lines(wb, cx)),
            )
            .children(goto_bar)
            .into_any_element(),
    )
}

#[inline(never)]
fn render_find_bar(
    wb: &PinaraWorkbench,
    window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let bars = &wb.editor_bars;
    let search = &bars.search;
    let muted = cx.theme().muted_foreground;
    let error_color = cx.theme().danger;
    let can_navigate = !search.matches.is_empty() && !wb.editor_bars_are_composing(cx);
    let match_label = if bars.find_input.read(cx).value().is_empty() {
        String::new()
    } else if search.too_many_matches() {
        tr!("panels.editor_bars.match_limit_exceeded").to_string()
    } else if search.error().is_some() {
        tr!("panels.editor_bars.invalid_pattern").to_string()
    } else if search.matches.is_empty() {
        tr!("panels.editor_bars.no_matches").to_string()
    } else {
        tr!(
            "panels.editor_bars.match_count",
            current = search.current.map(|index| index + 1).unwrap_or(0),
            total = search.matches.len()
        )
    };
    let chevron = motion::animated_chevron(
        "editor-find-replace",
        bars.replace_open,
        14.,
        muted,
        window,
        cx,
    );

    v_flex()
        .w_full()
        .bg(cx.theme().popover)
        .when(!bars.replace_open, |element| {
            element.border_b_1().border_color(cx.theme().border)
        })
        .child(
            h_flex()
                .w_full()
                .px_2p5()
                .py_1p5()
                .gap_1p5()
                .items_center()
                .flex_wrap()
                .child(
                    Button::new("find-toggle-replace")
                        .ghost()
                        .with_size(px(22.))
                        .icon(chevron)
                        .tooltip(tr!("panels.editor_bars.tooltip_toggle_replace"))
                        .on_click(cx.listener(|wb, _, _, cx| {
                            wb.editor_bars.replace_open = !wb.editor_bars.replace_open;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .w(px(240.))
                        .min_w(px(120.))
                        .child(Input::new(&bars.find_input).xsmall()),
                )
                .child(render_find_options(wb, cx))
                .child(
                    Button::new("find-matching-lines")
                        .ghost()
                        .xsmall()
                        .disabled(wb.editor_bars_are_composing(cx))
                        .label(tr!("panels.editor_bars.matching_lines"))
                        .tooltip(tr!("panels.editor_bars.tooltip_matching_lines"))
                        .when(search.lines.open, |button| button.bg(cx.theme().accent))
                        .on_click(
                            cx.listener(|wb, _, window, cx| wb.toggle_matching_lines(window, cx)),
                        ),
                )
                .child(
                    div()
                        .min_w(px(48.))
                        .text_xs()
                        .text_color(if search.error().is_some() {
                            error_color
                        } else {
                            muted
                        })
                        .child(match_label),
                )
                .child(
                    Button::new("find-prev")
                        .ghost()
                        .with_size(px(22.))
                        .disabled(!can_navigate)
                        .icon(PinaraIcon::ArrowUp)
                        .tooltip(tr!("panels.editor_bars.tooltip_prev_match"))
                        .on_click(
                            cx.listener(|wb, _, window, cx| wb.editor_find_previous(window, cx)),
                        ),
                )
                .child(
                    Button::new("find-next")
                        .ghost()
                        .with_size(px(22.))
                        .disabled(!can_navigate)
                        .icon(PinaraIcon::ArrowDown)
                        .tooltip(tr!("panels.editor_bars.tooltip_next_match"))
                        .on_click(cx.listener(|wb, _, window, cx| wb.editor_find_next(window, cx))),
                )
                .child(
                    Button::new("find-select-all")
                        .ghost()
                        .xsmall()
                        .disabled(!can_navigate)
                        .label(tr!("panels.editor_bars.select_all"))
                        .tooltip(tr!("panels.editor_bars.tooltip_select_all"))
                        .on_click(
                            cx.listener(|wb, _, window, cx| wb.editor_find_select_all(window, cx)),
                        ),
                )
                .child(div().flex_1())
                .child(
                    Button::new("find-close")
                        .ghost()
                        .with_size(px(22.))
                        .icon(PinaraIcon::Close)
                        .tooltip(tr!("panels.editor_bars.tooltip_close_find"))
                        .on_click(cx.listener(|wb, _, window, cx| {
                            wb.close_editor_bars(window, cx);
                        })),
                ),
        )
        .when_some(search.error().map(str::to_owned), |element, error| {
            element.child(
                div()
                    .px_2p5()
                    .pb_1p5()
                    .text_xs()
                    .text_color(error_color)
                    .child(error),
            )
        })
        .into_any_element()
}

#[inline(never)]
fn render_find_options(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let bars = &wb.editor_bars;
    let accent = cx.theme().accent;
    let composing = wb.editor_bars_are_composing(cx);
    let selection_available = bars.search.selection.is_some()
        || wb
            .active_tab_ref()
            .is_some_and(|tab| tab.editor.has_selection(cx));
    h_flex()
        .gap_1()
        .child(
            Button::new("find-toggle-case")
                .ghost()
                .xsmall()
                .disabled(composing)
                .label("Aa")
                .when(!bars.case_insensitive, |button| button.bg(accent))
                .tooltip(tr!("panels.editor_bars.tooltip_match_case"))
                .on_click(cx.listener(|wb, _, _, cx| wb.editor_find_toggle_case(cx))),
        )
        .child(
            Button::new("find-toggle-word")
                .ghost()
                .xsmall()
                .disabled(composing)
                .label("ab")
                .when(bars.search.whole_word, |button| button.bg(accent))
                .tooltip(tr!("panels.editor_bars.tooltip_whole_word"))
                .on_click(cx.listener(|wb, _, _, cx| wb.editor_find_toggle_word(cx))),
        )
        .child(
            Button::new("find-toggle-regex")
                .ghost()
                .xsmall()
                .disabled(composing)
                .label(".*")
                .when(bars.search.regular_expression, |button| button.bg(accent))
                .tooltip(tr!("panels.editor_bars.tooltip_regex"))
                .on_click(cx.listener(|wb, _, _, cx| wb.editor_find_toggle_regex(cx))),
        )
        .child(
            Button::new("find-toggle-selection")
                .ghost()
                .xsmall()
                .disabled(composing || (!selection_available && !bars.search.in_selection))
                .label(tr!("panels.editor_bars.selection"))
                .when(bars.search.in_selection, |button| button.bg(accent))
                .tooltip(tr!("panels.editor_bars.tooltip_selection"))
                .on_click(cx.listener(|wb, _, _, cx| wb.editor_find_toggle_selection(cx))),
        )
        .into_any_element()
}

#[inline(never)]
fn render_replace_bar(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let enabled = !wb.editor_bars.search.matches.is_empty() && wb.editor_find_can_replace(cx);
    h_flex()
        .w_full()
        .px_2p5()
        .pb_1p5()
        .pl(px(38.))
        .border_b_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().popover)
        .gap_1p5()
        .items_center()
        .flex_wrap()
        .child(
            div()
                .w(px(240.))
                .child(Input::new(&wb.editor_bars.replace_input).xsmall()),
        )
        .child(
            Button::new("replace-one")
                .ghost()
                .xsmall()
                .disabled(!enabled)
                .label(tr!("panels.editor_bars.btn_replace"))
                .tooltip(tr!("panels.editor_bars.tooltip_replace"))
                .on_click(cx.listener(|wb, _, window, cx| wb.editor_replace_current(window, cx))),
        )
        .child(
            Button::new("replace-all")
                .ghost()
                .xsmall()
                .disabled(!enabled)
                .label(tr!("panels.editor_bars.btn_replace_all"))
                .tooltip(tr!("panels.editor_bars.tooltip_replace_all"))
                .on_click(cx.listener(|wb, _, window, cx| wb.editor_replace_all(window, cx))),
        )
        .when(wb.editor_bars.search.regular_expression, |row| {
            row.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("panels.editor_bars.capture_hint")),
            )
        })
        .into_any_element()
}

#[inline(never)]
fn render_goto_bar(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let total_lines = wb
        .active_tab_ref()
        .map(|tab| tab.editor.line_count(cx))
        .unwrap_or(0);
    h_flex()
        .w_full()
        .px_2p5()
        .py_1p5()
        .border_b_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().popover)
        .gap_1p5()
        .items_center()
        .flex_wrap()
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(tr!("panels.editor_bars.goto_label", total = total_lines)),
        )
        .child(
            div()
                .w(px(220.))
                .child(Input::new(&wb.editor_bars.goto_input).xsmall()),
        )
        .child(
            Button::new("goto-confirm")
                .primary()
                .xsmall()
                .disabled(total_lines == 0 || wb.editor_bars_are_composing(cx))
                .label(tr!("panels.editor_bars.btn_goto"))
                .on_click(cx.listener(|wb, _, window, cx| wb.submit_goto_line(window, cx))),
        )
        .when(wb.editor_bars.goto_invalid, |row| {
            row.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .child(tr!("panels.editor_bars.invalid_location")),
            )
        })
        .child(div().flex_1())
        .child(
            Button::new("goto-close")
                .ghost()
                .with_size(px(22.))
                .icon(PinaraIcon::Close)
                .tooltip(tr!("panels.editor_bars.tooltip_close"))
                .on_click(cx.listener(|wb, _, window, cx| {
                    wb.close_editor_bars(window, cx);
                })),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::parse_goto_line_spec;

    #[test]
    fn parses_goto_line_and_column_specs() {
        assert_eq!(parse_goto_line_spec("42"), Some((42, None)));
        assert_eq!(parse_goto_line_spec("10:5"), Some((10, Some(5))));
        assert_eq!(parse_goto_line_spec("0:0"), Some((1, Some(1))));
        assert_eq!(parse_goto_line_spec(" 7 : 3 "), Some((7, Some(3))));
        assert_eq!(parse_goto_line_spec("7:"), Some((7, None)));
        for invalid in [
            "",
            "  ",
            "abc",
            "-1",
            "1:2:3",
            "1:-2",
            "4294967296",
            "2:4294967296",
        ] {
            assert_eq!(parse_goto_line_spec(invalid), None, "{invalid}");
        }
    }
}
