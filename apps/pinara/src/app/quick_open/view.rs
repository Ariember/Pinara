use gpui_kit::base::TestSupportExt as _;
use gpui_kit::base::input::{Enter, Escape, MoveDown, MovePageDown, MovePageUp, MoveUp};
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    kbd::Kbd,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ListHorizontalSizingBehavior,
    MouseButton, ParentElement as _, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, div, px, rems, uniform_list,
};
use pinara_core::tr;

use crate::icons::PinaraIcon;

use super::{Mode, PinaraWorkbench};

#[inline(never)]
pub(super) fn render(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    let state = &wb.quick_open;
    if !state.open || state.epoch != Some(wb.workspace_epoch) {
        return None;
    }
    let input = state.input.as_ref()?;
    let title = match state.query.mode {
        Mode::Files => tr!("workbench.quick_open.files_title"),
        Mode::Tabs => tr!("workbench.quick_open.tabs_title"),
        Mode::Symbols => tr!("workbench.quick_open.symbols_title"),
        Mode::Commands => tr!("workbench.quick_open.commands_title"),
        Mode::Languages => tr!("workbench.quick_open.languages_title"),
        Mode::Line => tr!("workbench.quick_open.line_title"),
    };
    let background = cx.theme().popover;
    let foreground = cx.theme().popover_foreground;
    let muted = cx.theme().muted_foreground;
    let border = cx.theme().border;
    let accent = cx.theme().accent;
    let count = state.results.len();
    let empty = if state.query.text.chars().count() > super::MAX_QUERY_CHARACTERS {
        tr!("workbench.quick_open.query_too_long")
    } else if state.query.invalid_location {
        tr!("workbench.quick_open.invalid_location")
    } else if state.source_loading || state.filtering {
        tr!("workbench.quick_open.loading")
    } else if matches!(
        state.query.mode,
        Mode::Symbols | Mode::Line | Mode::Languages
    ) && wb.tab_strip.active_id().is_none()
    {
        tr!("workbench.quick_open.no_active_document")
    } else if state.query.mode == Mode::Tabs && state.candidates.is_empty() {
        tr!("workbench.quick_open.no_tabs")
    } else if state.query.mode == Mode::Files
        && wb.workspace.is_none()
        && state.candidates.is_empty()
    {
        tr!("workbench.quick_open.no_workspace")
    } else if state.query.mode == Mode::Symbols && state.candidates.is_empty() {
        tr!("workbench.quick_open.no_symbols")
    } else {
        tr!("workbench.quick_open.no_results")
    };
    let modes = [
        (
            "quick-open-mode-files",
            Mode::Files,
            "",
            tr!("workbench.quick_open.mode_files"),
        ),
        (
            "quick-open-mode-tabs",
            Mode::Tabs,
            "#",
            tr!("workbench.quick_open.mode_tabs"),
        ),
        (
            "quick-open-mode-symbols",
            Mode::Symbols,
            "@",
            tr!("workbench.quick_open.mode_symbols"),
        ),
        (
            "quick-open-mode-commands",
            Mode::Commands,
            ">",
            tr!("workbench.quick_open.mode_commands"),
        ),
        (
            "quick-open-mode-languages",
            Mode::Languages,
            "%",
            tr!("workbench.quick_open.mode_languages"),
        ),
    ];
    let body = if count == 0 {
        div()
            .id("quick-open-empty")
            .w_full()
            .px_4()
            .py_5()
            .text_sm()
            .text_color(muted)
            .child(empty)
            .into_any_element()
    } else {
        render_results(wb, cx)
    };
    let status = if state.total_matches > super::MAX_RESULTS {
        tr!(
            "workbench.quick_open.results_limited",
            shown = count,
            total = state.total_matches
        )
    } else if state.source_loading || state.filtering {
        tr!("workbench.quick_open.loading").to_string()
    } else {
        tr!(
            "workbench.quick_open.results_count",
            count = state.total_matches
        )
    };
    let panel = v_flex()
        .id("pinara-quick-open")
        .role(Role::Dialog)
        .aria_label(title)
        .w(px(660.))
        .max_w_full()
        .max_h_full()
        .overflow_hidden()
        .rounded(px(8.))
        .border_1()
        .border_color(border)
        .bg(background)
        .text_color(foreground)
        .shadow_lg()
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .capture_action(cx.listener(|this, _: &Escape, window, cx| {
            if !this.quick_open.composing(cx) {
                this.close_quick_open(window, cx);
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
            if !this.quick_open.composing(cx) {
                this.move_quick_open_selection(-1, cx);
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
            if !this.quick_open.composing(cx) {
                this.move_quick_open_selection(1, cx);
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(|this, _: &MovePageUp, _, cx| {
            if !this.quick_open.composing(cx) {
                this.move_quick_open_selection(-8, cx);
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(|this, _: &MovePageDown, _, cx| {
            if !this.quick_open.composing(cx) {
                this.move_quick_open_selection(8, cx);
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(|this, _: &Enter, window, cx| {
            if !this.quick_open.composing(cx) {
                this.accept_quick_open(window, cx);
                cx.stop_propagation();
            }
        }))
        .child(
            h_flex()
                .px_3()
                .pt_2()
                .pb_1()
                .justify_between()
                .items_center()
                .child(div().text_sm().child(title))
                .child(
                    Button::new("quick-open-close")
                        .ghost()
                        .with_size(px(24.))
                        .icon(PinaraIcon::Close)
                        .tooltip(tr!("workbench.quick_open.close"))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.close_quick_open(window, cx)),
                        ),
                ),
        )
        .child(div().px_3().py_2().child(Input::new(input).small()))
        .child(
            h_flex()
                .px_3()
                .pb_2()
                .gap_1()
                .children(modes.into_iter().map(|(id, mode, prefix, label)| {
                    Button::new(id)
                        .ghost()
                        .xsmall()
                        .label(label)
                        .when(state.query.mode == mode, |button| button.bg(accent))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_quick_open(prefix, window, cx)
                        }))
                })),
        )
        .child(body)
        .when_some(state.notice.clone(), |panel, notice| {
            panel.child(
                div()
                    .px_3()
                    .py_2()
                    .text_xs()
                    .text_color(muted)
                    .child(notice),
            )
        })
        .child(
            h_flex()
                .border_t_1()
                .border_color(border)
                .px_3()
                .py_2()
                .gap_2()
                .text_xs()
                .text_color(muted)
                .child(div().flex_1().min_w_0().truncate().child(status))
                .child(Kbd::label("↑↓"))
                .child(tr!("workbench.quick_open.select_hint"))
                .child(Kbd::label("Enter"))
                .child(tr!("workbench.quick_open.accept_hint"))
                .child(Kbd::label("Esc")),
        );
    Some(
        div()
            .id("quick-open-overlay")
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(52.))
            .pb_4()
            .px_4()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.close_quick_open(window, cx);
                    cx.stop_propagation();
                }),
            )
            .child(panel)
            .into_any_element(),
    )
}

#[inline(never)]
fn render_results(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let count = wb.quick_open.results.len();
    let active_background = cx.theme().list_active;
    let hover_background = cx.theme().accent;
    let muted = cx.theme().muted_foreground;
    uniform_list(
        "quick-open-results",
        count,
        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
            range
                .filter_map(|row| {
                    let state = &this.quick_open;
                    let candidate = state
                        .results
                        .get(row)
                        .and_then(|index| state.candidates.get(*index))?;
                    let selected = row == state.selected;
                    Some(
                        h_flex()
                            .id(SharedString::from(format!("quick-open-result-{row}")))
                            .test_support()
                            .role(Role::ListItem)
                            .aria_label(format!("{} {}", candidate.label, candidate.detail))
                            .aria_selected(selected)
                            .when(selected, |row| row.aria_active_descendant())
                            .w_full()
                            .h(rems(2.75))
                            .px_3()
                            .gap_2()
                            .items_center()
                            .cursor_pointer()
                            .when(selected, |row| row.bg(active_background))
                            .hover(move |row| row.bg(hover_background))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.quick_open.selected = row;
                                this.accept_quick_open(window, cx);
                            }))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div().text_sm().truncate().child(candidate.label.clone()),
                                    )
                                    .when(!candidate.detail.is_empty(), |row| {
                                        row.child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .truncate()
                                                .child(candidate.detail.clone()),
                                        )
                                    }),
                            )
                            .when_some(candidate.badge.clone(), |row, badge| {
                                row.child(div().text_xs().text_color(muted).child(badge))
                            })
                            .when_some(candidate.shortcut.clone(), |row, key| {
                                row.child(Kbd::label(key))
                            })
                            .into_any_element(),
                    )
                })
                .collect::<Vec<_>>()
        }),
    )
    .w_full()
    .h(rems(count.min(8) as f32 * 2.75))
    .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::FitList)
    .track_scroll(&wb.quick_open.scroll)
    .into_any_element()
}
