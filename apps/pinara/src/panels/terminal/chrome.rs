//! Session tabs, split panes, search and context menus for the terminal dock.

use std::collections::HashMap;

use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _, Side, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    resizable::{h_resizable, resizable_panel},
    scroll::ScrollableMask,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, ClickEvent, Context, Entity, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use pinara_core::{
    TerminalSelection, ordered_shell_menu_choices, resolve_default_shell, shell_commands_equal, tr,
};

use crate::app::PinaraWorkbench;
use crate::icons::PinaraIcon;
use crate::panels::settings::SettingsPage;
use crate::ui;

#[derive(Clone)]
struct DraggedTerminalGroup {
    id: u64,
    label: String,
}

impl Render for DraggedTerminalGroup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .rounded(px(6.))
            .px_2()
            .py_1()
            .bg(cx.theme().popover)
            .text_sm()
            .text_color(cx.theme().foreground)
            .shadow_sm()
            .child(self.label.clone())
    }
}

fn terminal_menu_item(
    label: impl Into<SharedString>,
    shortcut: Option<&'static str>,
    disabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> PopupMenuItem {
    let label: SharedString = label.into();
    match shortcut {
        None => PopupMenuItem::new(label)
            .disabled(disabled)
            .on_click(on_click),
        Some(sc) => {
            let a11y = label.clone();
            PopupMenuItem::element(move |_window, cx| {
                let muted = cx.theme().muted_foreground;
                h_flex()
                    .w_full()
                    .flex_1()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(div().child(label.clone()))
                    .child(div().text_xs().text_color(muted).flex_shrink_0().child(sc))
            })
            .accessibility_label(a11y)
            .disabled(disabled)
            .on_click(on_click)
        }
    }
}

/// Builds the right-click context menu for the active terminal canvas surface.
pub fn build_terminal_surface_context_menu(
    view: Entity<PinaraWorkbench>,
    menu: PopupMenu,
    _window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let has_clipboard_text = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .is_some_and(|t| !t.is_empty());

    let (has_tab, has_selection, session_live, has_content, scrollback_len, scroll_offset) = {
        let wb = view.read(cx);
        if let Some(tab) = wb.terminal_panel.active_tab() {
            let has_sel = tab
                .selection
                .is_some_and(|s| !TerminalSelection::is_empty(s));
            (
                true,
                has_sel,
                tab.is_session_live(),
                tab.has_content(),
                tab.screen.scrollback_len(),
                tab.scroll_offset,
            )
        } else {
            (false, false, false, false, 0, 0)
        }
    };

    let v_copy = view.clone();
    let v_paste = view.clone();
    let v_sel_all = view.clone();
    let v_copy_all = view.clone();
    let v_find = view.clone();
    let v_clear = view.clone();
    let v_top = view.clone();
    let v_bot = view.clone();
    let v_new = view.clone();
    let v_dup = view.clone();
    let v_restart = view.clone();
    let v_close = view.clone();
    let v_settings = view;

    menu.min_w(px(232.0))
        .check_side(Side::Right)
        .item(terminal_menu_item(
            tr!("panels.terminal.ctx_copy"),
            Some("Ctrl+Shift+C"),
            !has_selection,
            move |_, _window, cx| {
                v_copy.update(cx, |wb, cx| {
                    wb.copy_active_terminal_selection(true, cx);
                });
            },
        ))
        .item(terminal_menu_item(
            tr!("panels.terminal.ctx_paste"),
            Some("Ctrl+V"),
            !has_clipboard_text || !session_live,
            move |_, _window, cx| {
                v_paste.update(cx, |wb, cx| {
                    wb.paste_clipboard_into_active_terminal(cx);
                });
            },
        ))
        .item(terminal_menu_item(
            tr!("panels.terminal.ctx_select_all"),
            Some("Ctrl+Shift+A"),
            !has_content,
            move |_, _window, cx| {
                v_sel_all.update(cx, |wb, cx| {
                    wb.select_all_active_terminal(cx);
                });
            },
        ))
        .item(terminal_menu_item(
            tr!("panels.terminal.ctx_copy_all_output"),
            None,
            !has_content,
            move |_, _window, cx| {
                v_copy_all.update(cx, |wb, cx| {
                    wb.copy_all_active_terminal_output(cx);
                });
            },
        ))
        .separator()
        .item(terminal_menu_item(
            tr!("panels.terminal.ctx_find"),
            Some("Ctrl+Shift+F"),
            !has_tab,
            move |_, window, cx| {
                v_find.update(cx, |wb, cx| {
                    wb.open_terminal_find_bar(window, cx);
                });
            },
        ))
        .item(terminal_menu_item(
            tr!("panels.terminal.ctx_clear"),
            Some("Ctrl+K"),
            !has_tab,
            move |_, _window, cx| {
                v_clear.update(cx, |wb, cx| {
                    wb.clear_active_terminal(cx);
                });
            },
        ))
        .item(terminal_menu_item(
            tr!("panels.terminal.ctx_scroll_to_top"),
            None,
            scrollback_len == 0 || scroll_offset >= scrollback_len,
            move |_, _window, cx| {
                v_top.update(cx, |wb, cx| {
                    wb.scroll_active_terminal_to_top(cx);
                });
            },
        ))
        .item(terminal_menu_item(
            tr!("panels.terminal.ctx_scroll_to_bottom"),
            None,
            scroll_offset == 0,
            move |_, _window, cx| {
                v_bot.update(cx, |wb, cx| {
                    wb.scroll_active_terminal_to_bottom(cx);
                });
            },
        ))
        .separator()
        .item(terminal_menu_item(
            tr!("panels.terminal.ctx_new_terminal"),
            Some("Ctrl+Shift+`"),
            false,
            move |_, window, cx| {
                v_new.update(cx, |wb, cx| {
                    wb.new_default_terminal_tab(window, cx);
                });
            },
        ))
        .item(terminal_menu_item(
            tr!("panels.terminal.ctx_duplicate_tab"),
            None,
            !has_tab,
            move |_, window, cx| {
                v_dup.update(cx, |wb, cx| {
                    wb.duplicate_active_terminal_tab(window, cx);
                });
            },
        ))
        .item(terminal_menu_item(
            tr!("panels.terminal.ctx_restart_terminal"),
            None,
            !has_tab,
            move |_, window, cx| {
                v_restart.update(cx, |wb, cx| {
                    wb.restart_active_terminal_tab(window, cx);
                });
            },
        ))
        .item(terminal_menu_item(
            tr!("panels.terminal.ctx_close_terminal"),
            Some("Ctrl+Shift+W"),
            !has_tab,
            move |_, window, cx| {
                v_close.update(cx, |wb, cx| {
                    wb.close_active_terminal_tab(window, cx);
                });
            },
        ))
        .separator()
        .item(terminal_menu_item(
            tr!("panels.terminal.ctx_terminal_settings"),
            None,
            false,
            move |_, window, cx| {
                v_settings.update(cx, |wb, cx| {
                    wb.open_settings_modal(Some(SettingsPage::Terminal), window, cx);
                });
            },
        ))
}

/// Builds the right-click context menu for an individual terminal tab pill (`tab_id`).
pub fn build_terminal_tab_context_menu(
    view: Entity<PinaraWorkbench>,
    tab_id: u64,
    menu: PopupMenu,
    _window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let snapshot = {
        let wb = view.read(cx);
        let tp = &wb.terminal_panel;
        tp.tab(tab_id).map(|tab| {
            let has_cwd = tab.screen.cwd().is_some_and(|s| !s.trim().is_empty());
            (
                has_cwd,
                tp.groups().count(),
                tp.has_exited_tabs(),
                tp.tabs
                    .iter()
                    .filter(|t| t.group_id == tab.group_id)
                    .count()
                    > 1,
            )
        })
    };

    let Some((has_cwd, total_tabs, has_exited, multiple_panes)) = snapshot else {
        return menu;
    };

    let v_rename = view.clone();
    let v_dup = view.clone();
    let v_restart = view.clone();
    let v_copy_cmd = view.clone();
    let v_copy_cwd = view.clone();
    let v_clear = view.clone();
    let v_close = view.clone();
    let v_close_others = view.clone();
    let v_close_pane = view.clone();
    let v_close_exited = view;

    menu.min_w(px(212.0))
        .check_side(Side::Right)
        .item(
            PopupMenuItem::new(tr!("panels.terminal.tab_ctx_rename")).on_click(
                move |_, window, cx| {
                    v_rename.update(cx, |wb, cx| {
                        wb.begin_rename_terminal_tab(tab_id, window, cx);
                    });
                },
            ),
        )
        .item(
            PopupMenuItem::new(tr!("panels.terminal.tab_ctx_duplicate")).on_click(
                move |_, window, cx| {
                    v_dup.update(cx, |wb, cx| {
                        wb.duplicate_terminal_tab(tab_id, window, cx);
                    });
                },
            ),
        )
        .item(
            PopupMenuItem::new(tr!("panels.terminal.tab_ctx_restart")).on_click(
                move |_, window, cx| {
                    v_restart.update(cx, |wb, cx| {
                        wb.restart_terminal_tab(tab_id, window, cx);
                    });
                },
            ),
        )
        .item(
            PopupMenuItem::new(tr!("panels.terminal.tab_ctx_copy_command")).on_click(
                move |_, _window, cx| {
                    v_copy_cmd.update(cx, |wb, cx| {
                        wb.copy_terminal_tab_launch_command(tab_id, cx);
                    });
                },
            ),
        )
        .when(has_cwd, |m| {
            m.item(
                PopupMenuItem::new(tr!("panels.terminal.tab_ctx_copy_cwd")).on_click(
                    move |_, _window, cx| {
                        v_copy_cwd.update(cx, |wb, cx| {
                            wb.copy_terminal_tab_cwd(tab_id, cx);
                        });
                    },
                ),
            )
        })
        .item(
            PopupMenuItem::new(tr!("panels.terminal.tab_ctx_clear")).on_click(
                move |_, _window, cx| {
                    v_clear.update(cx, |wb, cx| {
                        wb.clear_terminal_tab(tab_id, cx);
                    });
                },
            ),
        )
        .when(multiple_panes, |menu| {
            menu.item(
                PopupMenuItem::new(tr!("panels.terminal.close_pane")).on_click(
                    move |_, window, cx| {
                        v_close_pane.update(cx, |wb, cx| wb.close_terminal_tab(tab_id, window, cx))
                    },
                ),
            )
        })
        .separator()
        .item(
            PopupMenuItem::new(tr!("panels.terminal.tab_ctx_close")).on_click(
                move |_, window, cx| {
                    v_close.update(cx, |wb, cx| {
                        wb.close_terminal_group(tab_id, window, cx);
                    });
                },
            ),
        )
        .item(
            PopupMenuItem::new(tr!("panels.terminal.tab_ctx_close_others"))
                .disabled(total_tabs <= 1)
                .on_click(move |_, window, cx| {
                    v_close_others.update(cx, |wb, cx| {
                        wb.close_other_terminal_tabs(tab_id, window, cx);
                    });
                }),
        )
        .item(
            PopupMenuItem::new(tr!("panels.terminal.tab_ctx_close_exited"))
                .disabled(!has_exited)
                .on_click(move |_, window, cx| {
                    v_close_exited.update(cx, |wb, cx| {
                        wb.close_exited_terminal_tabs(window, cx);
                    });
                }),
        )
}

// ---------------------------------------------------------------------------
// Integrated Terminal Panel Body
// ---------------------------------------------------------------------------

#[inline(never)]
pub fn render_terminal_panel_body(
    wb: &PinaraWorkbench,
    window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let tab_bar = render_terminal_session_tab_bar(wb, cx);
    let find_bar = render_terminal_find_bar(wb, cx);
    let body = render_terminal_dock_body(wb, window, cx);

    v_flex()
        .id("pinara-terminal-panel-body")
        .size_full()
        .min_h_0()
        .bg(cx.theme().background)
        .child(tab_bar)
        .child(
            div()
                .relative()
                .w_full()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(body)
                .children(find_bar),
        )
        .into_any_element()
}

#[inline(never)]
fn render_terminal_session_tab_bar(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let is_dark = theme.is_dark();
    let border_color = theme.border;
    let fg = theme.foreground;
    let muted_fg = theme.muted_foreground;
    let danger = theme.danger;
    let danger_fg = theme.danger_foreground;
    let tab_hover_bg = theme.muted.opacity(0.65);
    let accent_bg = theme.accent;
    let card_bg = theme.background;
    let tab_fill = theme.muted;

    let tp = &wb.terminal_panel;
    let active_id = tp.active_tab_id;
    let renaming_id = tp.renaming_tab_id;
    let rename_input = tp.rename_input.clone();
    let find_open = tp.find_open;
    let configured_shell = wb.settings_ui.config.terminal_shell.as_deref();
    let default_shell = resolve_default_shell(configured_shell, &tp.detected_shells);
    let menu_shells = ordered_shell_menu_choices(configured_shell, &tp.detected_shells);

    // Disambiguate duplicate auto/custom base titles (`PowerShell`, `PowerShell 2`, ...).
    let mut name_totals: HashMap<String, usize> = HashMap::new();
    for group in tp.groups() {
        let tab = super::TerminalPanelState::front(group);
        *name_totals.entry(tab.base_label()).or_insert(0) += 1;
    }
    let mut seen_counts: HashMap<String, usize> = HashMap::new();

    let mut tab_pills: Vec<AnyElement> = Vec::with_capacity(tp.tabs.len());
    for group in tp.groups() {
        let tab = super::TerminalPanelState::front(group);
        let base = tab.base_label();
        let seq = seen_counts.entry(base.clone()).or_insert(0);
        *seq += 1;
        let has_custom = tab
            .custom_title
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let label = if !has_custom && name_totals.get(&base).copied().unwrap_or(0) > 1 && *seq > 1 {
            format!("{base} {}", *seq)
        } else {
            base
        };

        let tab_id = tab.id;
        let is_active = active_id == Some(tab_id);
        let is_renaming = renaming_id == Some(tab_id);
        let is_exited = tab.exited_code.is_some();
        let non_zero_exit = tab.exited_code.filter(|&code| code != 0);
        let is_err = tab.error_message.is_some() || non_zero_exit.is_some();

        let group_id = tab.group_id;
        let hover_group = SharedString::from(format!("terminal-tab-{group_id}"));
        let drag = DraggedTerminalGroup {
            id: group_id,
            label: label.clone(),
        };

        let tab_tooltip = match (tab.pid, tab.exited_code) {
            (Some(pid), None) => {
                format!("{} (PID {}) · {}", tab.shell.name, pid, tab.shell.command)
            }
            (_, Some(code)) => tr!(
                "panels.terminal.tab_tooltip_exited",
                name = tab.shell.name,
                code = code
            ),
            _ => format!("{} · {}", tab.shell.name, tab.shell.command),
        };

        let title_slot: AnyElement = if is_renaming && let Some(input) = rename_input.as_ref() {
            div()
                .id(("terminal-tab-rename-wrap", tab_id))
                .w(px(136.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(|_, _, cx| cx.stop_propagation())
                .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    let ks = &event.keystroke;
                    if ks.key == "escape"
                        && !ks.modifiers.control
                        && !ks.modifiers.alt
                        && !ks.modifiers.shift
                    {
                        this.cancel_terminal_tab_rename(window, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(Input::new(input).xsmall())
                .into_any_element()
        } else {
            div()
                .text_size(px(12.0))
                .min_w_0()
                .max_w(px(164.0))
                .truncate()
                .when(is_active, |d| d.font_weight(FontWeight::MEDIUM))
                .text_color(if is_exited && !is_err {
                    muted_fg.opacity(0.78)
                } else if is_active {
                    fg
                } else {
                    muted_fg
                })
                .child(label)
                .into_any_element()
        };

        let view_for_ctx = cx.entity();
        let pill_inner = h_flex()
            .id(("terminal-tab", group_id))
            .group(hover_group.clone())
            .h(px(26.0))
            .pl(px(10.))
            .pr_1()
            .gap_1p5()
            .items_center()
            .min_w(px(58.))
            .overflow_hidden()
            .rounded(px(6.0))
            .cursor_pointer()
            .when(!is_active, |d| d.hover(move |s| s.bg(tab_hover_bg)))
            .when(is_active, |d| d.bg(tab_fill))
            .on_drag(drag, |item, _, _, cx| cx.new(|_| item.clone()))
            .drag_over::<DraggedTerminalGroup>(move |s, _, _, _| s.bg(tab_hover_bg))
            .on_drop(cx.listener(move |wb, drag: &DraggedTerminalGroup, _, cx| {
                wb.terminal_panel.move_group(drag.id, group_id);
                cx.notify();
            }))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.select_terminal_tab(tab_id, window, cx);
                if matches!(event, ClickEvent::Mouse(event) if event.down.click_count == 2) {
                    this.begin_rename_terminal_tab(tab_id, window, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.close_terminal_group(tab_id, window, cx);
                }),
            )
            .when(group.len() > 1, |row| {
                row.child(PinaraIcon::SplitView.sized(12.).text_color(muted_fg))
            })
            .child(title_slot)
            .when_some(non_zero_exit, |row, code| {
                row.child(ui::micro_badge(
                    format!("{code}"),
                    danger.opacity(0.16),
                    if is_dark {
                        danger
                    } else {
                        danger_fg.opacity(0.95)
                    },
                ))
            })
            .child(
                div()
                    .flex_shrink_0()
                    .when(!is_active, |d| {
                        d.invisible().group_hover(hover_group, |s| s.visible())
                    })
                    .child(
                        Button::new(("terminal-tab-close", tab_id))
                            .ghost()
                            .with_size(px(18.0))
                            .icon(PinaraIcon::Close.sized(11.0).text_color(muted_fg))
                            .tooltip(tr!(
                                "panels.terminal.tab_close_tooltip",
                                detail = tab_tooltip
                            ))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_terminal_group(tab_id, window, cx);
                            })),
                    ),
            )
            .context_menu(move |menu, window, cx| {
                build_terminal_tab_context_menu(view_for_ctx.clone(), tab_id, menu, window, cx)
            });

        tab_pills.push(pill_inner.into_any_element());
    }

    let scroll_handle = tp.tab_scroll_handle.clone();
    let scrollable_tabs = h_flex()
        .id("terminal-tabs-viewport")
        .relative()
        .min_w_0()
        .flex_shrink(1.0)
        .overflow_x_hidden()
        .child(
            h_flex()
                .id("terminal-tabs-scroll")
                .min_w_0()
                .items_center()
                .gap_1()
                .overflow_x_scroll()
                .track_scroll(&scroll_handle)
                .occlude()
                .children(tab_pills),
        )
        .child(ScrollableMask::vertical_wheel(&scroll_handle));

    let new_tab_btn = Button::new("terminal-new-default-tab")
        .ghost()
        .with_size(px(22.0))
        .icon(PinaraIcon::Plus.sized(13.0))
        .tooltip(tr!(
            "panels.terminal.new_default_tooltip",
            name = default_shell.name
        ))
        .on_click(cx.listener(|this, _, window, cx| {
            this.new_default_terminal_tab(window, cx);
        }));

    let view = cx.entity();
    let default_cmd = default_shell.command.clone();
    let shell_menu_btn = Button::new("terminal-shell-menu")
        .ghost()
        .with_size(px(20.0))
        .icon(PinaraIcon::ChevronDown.sized(11.5))
        .tooltip(tr!("panels.terminal.shell_menu_tooltip"))
        .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
            menu = menu.item(PopupMenuItem::label(tr!(
                "panels.terminal.shell_menu_title"
            )));
            for shell in &menu_shells {
                let shell_clone = shell.clone();
                let is_def = shell_commands_equal(&shell.command, &default_cmd);
                let label = if is_def {
                    tr!("panels.terminal.shell_default_item", name = shell.name)
                } else {
                    shell.name.clone()
                };
                let v = view.clone();
                menu = menu.item(PopupMenuItem::new(label).checked(is_def).on_click(
                    move |_, window, cx| {
                        let chosen = shell_clone.clone();
                        v.update(cx, |this, cx| {
                            this.spawn_terminal_tab_with_shell(chosen, true, window, cx);
                        });
                    },
                ));
            }
            let v_refresh = view.clone();
            let v_settings = view.clone();
            menu = menu
                .separator()
                .item(
                    PopupMenuItem::new(tr!("panels.terminal.menu_rescan_shells")).on_click(
                        move |_, _, cx| {
                            v_refresh.update(cx, |this, cx| {
                                this.refresh_detected_terminal_shells(cx);
                            });
                        },
                    ),
                )
                .item(
                    PopupMenuItem::new(tr!("panels.terminal.menu_terminal_settings")).on_click(
                        move |_, window, cx| {
                            v_settings.update(cx, |this, cx| {
                                this.open_settings_modal(Some(SettingsPage::Terminal), window, cx);
                            });
                        },
                    ),
                );
            menu
        });

    let has_active_tab = tp.active_tab().is_some();

    h_flex()
        .id("pinara-terminal-panel-header")
        .w_full()
        .h(px(34.0))
        .flex_shrink_0()
        .px(px(6.))
        .gap(px(2.))
        .items_center()
        .bg(card_bg)
        .border_b_1()
        .border_color(border_color)
        .overflow_hidden()
        .child(scrollable_tabs)
        .child(new_tab_btn)
        .when(
            !tp.detected_shells.is_empty() || configured_shell.is_some(),
            |row| row.child(shell_menu_btn),
        )
        .child(div().flex_1().min_w(px(4.0)))
        .when(has_active_tab, |row| {
            row.child(
                Button::new("terminal-find-toggle")
                    .ghost()
                    .with_size(px(ui::ICON_BTN_COMPACT))
                    .when(find_open, |b| b.bg(accent_bg))
                    .icon(PinaraIcon::Search)
                    .tooltip(tr!("panels.terminal.tooltip_find"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_terminal_find_bar(window, cx);
                    })),
            )
            .child(
                Button::new("terminal-split")
                    .ghost()
                    .with_size(px(ui::ICON_BTN_COMPACT))
                    .icon(PinaraIcon::SplitView)
                    .tooltip(tr!("panels.terminal.split"))
                    .on_click(
                        cx.listener(|wb, _, window, cx| wb.split_active_terminal(window, cx)),
                    ),
            )
        })
        .child(
            Button::new("terminal-maximize")
                .ghost()
                .with_size(px(ui::ICON_BTN_COMPACT))
                .icon(if tp.maximized {
                    PinaraIcon::WindowRestore
                } else {
                    PinaraIcon::WindowMaximize
                })
                .tooltip(if tp.maximized {
                    tr!("panels.terminal.restore")
                } else {
                    tr!("panels.terminal.maximize")
                })
                .on_click(cx.listener(|wb, _, _, cx| {
                    wb.terminal_panel.maximized = !wb.terminal_panel.maximized;
                    cx.notify();
                })),
        )
        .child(
            Button::new("terminal-collapse")
                .ghost()
                .with_size(px(ui::ICON_BTN_COMPACT))
                .icon(PinaraIcon::ChevronDown)
                .tooltip(tr!("panels.terminal.tooltip_collapse"))
                .on_click(
                    cx.listener(|this, _, window, cx| this.toggle_terminal_panel(window, cx)),
                ),
        )
        .into_any_element()
}

#[inline(never)]
fn render_terminal_find_bar(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    let tp = &wb.terminal_panel;
    if !tp.find_open {
        return None;
    }
    let find_input = tp.find_input.as_ref()?;

    let theme = cx.theme();
    let border_color = theme.border;
    let muted_fg = theme.muted_foreground;
    let danger = theme.danger;
    let accent_bg = theme.accent;
    let bar_bg = theme.popover;

    let has_query = !tp.find_query.is_empty();
    let total = tp.find_matches.len();
    let active_1based = if total == 0 {
        0
    } else {
        (tp.find_active_ix.min(total - 1)) + 1
    };
    let count_text = if !has_query {
        String::new()
    } else if total == 0 {
        tr!("panels.terminal.find_no_matches").to_string()
    } else {
        tr!(
            "panels.terminal.find_match_count",
            current = active_1based,
            total = total
        )
    };
    let count_color = if has_query && total == 0 {
        danger
    } else {
        muted_fg
    };
    let case_sensitive = tp.find_case_sensitive;

    Some(
        h_flex()
            .id("pinara-terminal-find-bar")
            .absolute()
            .right(px(6.))
            .top(px(2.))
            .max_w_full()
            .occlude()
            .rounded(px(6.))
            .h(px(32.0))
            .flex_shrink_0()
            .px_3()
            .gap_1p5()
            .items_center()
            .bg(bar_bg)
            .border_1()
            .border_color(border_color)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let ks = &event.keystroke;
                if ks.key == "escape"
                    && !ks.modifiers.control
                    && !ks.modifiers.alt
                    && !ks.modifiers.shift
                {
                    this.close_terminal_find_bar(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(PinaraIcon::Search.sized(13.0).text_color(muted_fg))
            .child(
                div()
                    .min_w_0()
                    .w(px(174.))
                    .child(Input::new(find_input).xsmall()),
            )
            .child(
                Button::new("terminal-find-case")
                    .ghost()
                    .xsmall()
                    .compact()
                    .label("Aa")
                    .when(case_sensitive, |b| b.bg(accent_bg))
                    .tooltip(tr!("panels.terminal.find_tooltip_case"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_terminal_find_case_sensitive(cx);
                    })),
            )
            .when(!count_text.is_empty(), |row| {
                row.child(
                    div()
                        .min_w(px(44.0))
                        .px_1()
                        .text_xs()
                        .text_color(count_color)
                        .child(count_text),
                )
            })
            .child(
                Button::new("terminal-find-prev")
                    .ghost()
                    .with_size(px(22.0))
                    .disabled(total == 0)
                    .icon(PinaraIcon::ArrowUp)
                    .tooltip(tr!("panels.terminal.find_tooltip_prev"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.terminal_find_prev(cx);
                    })),
            )
            .child(
                Button::new("terminal-find-next")
                    .ghost()
                    .with_size(px(22.0))
                    .disabled(total == 0)
                    .icon(PinaraIcon::ArrowDown)
                    .tooltip(tr!("panels.terminal.find_tooltip_next"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.terminal_find_next(cx);
                    })),
            )
            .child(
                Button::new("terminal-find-close")
                    .ghost()
                    .with_size(px(22.0))
                    .icon(PinaraIcon::Close)
                    .tooltip(tr!("panels.terminal.find_tooltip_close"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_terminal_find_bar(window, cx);
                    })),
            )
            .into_any_element(),
    )
}

#[inline(never)]
fn render_terminal_dock_body(
    wb: &PinaraWorkbench,
    _window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let Some(tab) = wb.terminal_panel.active_tab() else {
        return ui::empty_state(
            tr!("panels.terminal.empty_no_tabs"),
            tr!("panels.terminal.empty_no_tabs_hint"),
            Button::new("terminal-empty-spawn")
                .primary()
                .xsmall()
                .icon(PinaraIcon::Terminal.sized(13.0))
                .label(tr!("panels.terminal.btn_new_default"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.new_default_terminal_tab(window, cx);
                })),
            cx,
        );
    };

    let panes: Vec<_> = wb
        .terminal_panel
        .tabs
        .iter()
        .filter(|t| t.group_id == tab.group_id)
        .collect();
    if panes.len() == 1 {
        return render_pane(tab, cx);
    }
    let mut split = h_resizable(("terminal-panes", tab.group_id));
    for pane in panes {
        split = split.child(
            resizable_panel()
                .size_range(px(80.)..gpui_kit::Pixels::MAX)
                .child(render_pane(pane, cx)),
        );
    }
    split.into_any_element()
}

fn render_pane(tab: &super::TerminalTab, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let theme = cx.theme();
    let muted_fg = theme.muted_foreground;
    let danger = theme.danger;
    let border = theme.border;
    let id = tab.id;
    let banner = if let Some(err) = &tab.error_message {
        Some(
            h_flex()
                .w_full()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .justify_between()
                .bg(danger.opacity(0.12))
                .border_b_1()
                .border_color(danger.opacity(0.35))
                .child(
                    div()
                        .text_xs()
                        .text_color(danger)
                        .child(tr!("panels.terminal.spawn_failed_banner", err = err)),
                )
                .child(
                    Button::new(("terminal-error-open-settings", id))
                        .outline()
                        .xsmall()
                        .compact()
                        .label(tr!("panels.terminal.btn_terminal_settings"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_settings_modal(Some(SettingsPage::Terminal), window, cx);
                        })),
                )
                .into_any_element(),
        )
    } else {
        tab.exited_code.map(|code| {
            h_flex()
                .w_full()
                .px_3()
                .py_1()
                .gap_2()
                .items_center()
                .justify_between()
                .bg(theme.muted.opacity(0.55))
                .border_b_1()
                .border_color(border)
                .child(
                    div()
                        .text_xs()
                        .text_color(muted_fg)
                        .child(tr!("panels.terminal.exited_banner", code = code)),
                )
                .child(
                    Button::new(("terminal-exited-restart-banner", id))
                        .outline()
                        .xsmall()
                        .compact()
                        .icon(PinaraIcon::Refresh.sized(12.0))
                        .label(tr!("panels.terminal.btn_restart"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.restart_terminal_tab(id, window, cx);
                        })),
                )
                .into_any_element()
        })
    };

    v_flex()
        .size_full()
        .min_h_0()
        .children(banner)
        .child(div().w_full().flex_1().min_h_0().child(tab.surface.clone()))
        .into_any_element()
}
