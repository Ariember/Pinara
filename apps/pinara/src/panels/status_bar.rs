//! bottom status bar (interactive breadcrumbs, Git worktree & branch pickers,
//! compact L:C / EOL / Encoding / Indent / Language pickers, read-only lock, Git/panel/settings
//! toggles, plus retained embedded CMake / Build / Diagnostics / LSP quick buttons).

use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    popover::{Popover, PopoverState},
    scroll::ScrollableElement as _,
    status_bar::StatusBar,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, Context, Entity, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, div, px, rems,
};
use pinara_core::{AppThemePreference, DocumentId, LineEnding, TextEncoding, tr};

use crate::app::PinaraWorkbench;
use crate::editor::ALL_LANGUAGES;
use crate::icons::PinaraIcon;
use crate::panels::breadcrumb_picker::render_status_breadcrumbs;
use crate::panels::build_output::ResultsTab;
use crate::panels::workspace_search::SidebarView;
use crate::ui;

/// Uniform control height / square icon-button box in the 28px bottom status bar (`3px` vertical inset).
pub(crate) const STATUS_BAR_BTN_SIZE: f32 = 22.0;
/// Horizontal padding for text and icon+text status bar buttons so glyph inset matches `22×22` icon buttons.
const STATUS_BAR_TEXT_BTN_PX: f32 = 5.0;
/// Uniform compact spacing between all right-side status bar controls and dividers.
const STATUS_BAR_ITEM_GAP: f32 = 2.0;

fn status_icon_button(id: &'static str, icon: PinaraIcon) -> Button {
    Button::new(id)
        .ghost()
        .with_size(px(STATUS_BAR_BTN_SIZE))
        .icon(icon)
}

fn status_text_button(id: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .xsmall()
        .h(px(STATUS_BAR_BTN_SIZE))
        .px(px(STATUS_BAR_TEXT_BTN_PX))
}

fn status_vdivider(cx: &gpui_kit::App) -> AnyElement {
    div()
        .w(px(1.))
        .h(px(13.))
        .flex_shrink_0()
        .bg(cx.theme().border)
        .into_any_element()
}

#[inline(never)]
pub fn render_workbench_status_bar(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let cfg = &wb.settings_ui.config;
    let active_id = wb.active_tab_id_live();
    let active_tab = wb.active_tab_ref();
    let theme = cx.theme();
    let muted_fg = theme.muted_foreground;
    let is_dark = theme.is_dark();

    // Left: interactive breadcrumb path (`Root › dir › file.ext`)
    let breadcrumbs = render_status_breadcrumbs(wb, cx);

    // Workspace trust indicator (only shown when a workspace folder is open)
    let workspace_trust_btn = render_workspace_trust_control(wb, cx);

    // Git worktree & branch pickers
    let git_worktree_btn = cfg
        .git_enabled
        .then(|| render_git_worktree_control(wb, cx))
        .flatten();
    let git_branch_btn = cfg
        .git_enabled
        .then(|| render_git_branch_control(wb, cx))
        .flatten();

    // Document status group (`1:1`, `CRLF`, `UTF-8`, `空格: 4`, `C`)
    let cursor_btn = render_cursor_position_control(wb, cx);
    let eol_btn = render_eol_control(active_id, active_tab.map(|t| t.meta.line_ending), cx);
    let enc_btn = render_encoding_control(
        active_id,
        active_tab.map(|t| t.meta.encoding),
        active_tab.is_some_and(|t| t.meta.is_untitled),
        cx,
    );
    let indent_btn = render_indent_control(
        active_id,
        active_tab.map(|t| (t.editor.tab_width(), t.editor.insert_spaces())),
        cx,
    );
    let lang_btn = render_language_control(
        active_id,
        active_tab.map(|t| {
            (
                t.editor.language_id(),
                t.editor.language_display(),
                t.editor.is_language_auto(),
            )
        }),
        cx,
    );

    // Rightmost icon cluster: Read-only lock, results, terminal, theme and settings
    let readonly_btn = active_tab.map(|tab| {
        let locked = tab.is_readonly();
        let can_toggle = !tab.meta.disk_metadata.read_only;
        status_icon_button(
            "status-readonly-lock",
            if locked {
                PinaraIcon::Lock
            } else {
                PinaraIcon::Unlock
            },
        )
        .disabled(!can_toggle)
        .when(locked, |b| b.bg(cx.theme().accent))
        .tooltip(if tab.meta.disk_metadata.read_only {
            tr!("panels.status_bar.readonly_disk_tooltip")
        } else if locked {
            tr!("panels.status_bar.readonly_locked_tooltip")
        } else {
            tr!("panels.status_bar.readonly_unlocked_tooltip")
        })
        .on_click(cx.listener(|this, _, _, cx| {
            this.toggle_active_tab_readonly(cx);
        }))
    });

    let results_open = wb.results_tab.is_some();
    let panel_button = status_icon_button("status-results-toggle", PinaraIcon::PanelBottom)
        .when(results_open, |b| b.bg(cx.theme().accent))
        .tooltip(format!(
            "{} · {}",
            if results_open {
                tr!("panels.status_bar.results_collapse")
            } else {
                tr!("panels.status_bar.results_open")
            },
            wb.build_panel.status_badge_label()
        ))
        .on_click(cx.listener(|this, _, _, cx| {
            this.results_tab = if this.results_tab.is_some() {
                None
            } else {
                Some(ResultsTab::Output)
            };
            cx.notify();
        }));

    let terminal_open = wb.is_terminal_panel_visible();
    let terminal_running = wb.terminal_panel.running_count();
    let terminal_toggle_btn = cfg.terminal_enabled.then(|| {
        let tooltip = if terminal_running > 0 {
            tr!(
                "panels.status_bar.terminal_tooltip_running",
                count = terminal_running
            )
        } else {
            tr!("panels.status_bar.terminal_tooltip").to_string()
        };
        status_icon_button("btn-status-terminal", PinaraIcon::Terminal)
            .when(terminal_open, |b| b.bg(cx.theme().accent))
            .tooltip(tooltip)
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_terminal_panel(window, cx);
            }))
    });

    let theme_btn = status_icon_button(
        "btn-toggle-theme",
        if is_dark {
            PinaraIcon::Sun
        } else {
            PinaraIcon::Moon
        },
    )
    .tooltip(if is_dark {
        tr!("panels.status_bar.theme_to_light")
    } else {
        tr!("panels.status_bar.theme_to_dark")
    })
    .on_click(cx.listener(|this, _, window, cx| {
        let next = if cx.theme().is_dark() {
            AppThemePreference::Light
        } else {
            AppThemePreference::Dark
        };
        this.update_app_settings(|s| s.theme = next, window, cx);
    }));

    let settings_btn = status_icon_button("btn-status-settings", PinaraIcon::Settings)
        .when(wb.settings_ui.open, |b| b.bg(cx.theme().accent))
        .tooltip(tr!(
            "panels.status_bar.settings_tooltip",
            summary = wb.tools_settings.status_bar_summary()
        ))
        .on_click(cx.listener(|this, _, window, cx| {
            this.toggle_settings_modal(window, cx);
        }));

    let mut right_items: Vec<AnyElement> = Vec::with_capacity(16);
    if let Some(trust_btn) = workspace_trust_btn {
        right_items.push(trust_btn);
    }
    if cfg.embedded_module_enabled || cfg.lsp_module_enabled {
        push_embedded_status_items(&mut right_items, wb, cx);
        right_items.push(status_vdivider(cx));
    }
    if let Some(wt) = git_worktree_btn {
        right_items.push(wt);
    }
    if let Some(br) = git_branch_btn {
        right_items.push(br);
    }
    right_items.extend(wb.vim_status(cx));
    if let Some(pos) = cursor_btn {
        right_items.push(pos);
    }
    if active_tab.is_some() {
        right_items.push(eol_btn);
        right_items.push(enc_btn);
        right_items.push(indent_btn);
        right_items.push(lang_btn);
    }
    if let Some(ro) = readonly_btn {
        right_items.push(ro.into_any_element());
    }
    right_items.push(panel_button.into_any_element());
    if let Some(term_btn) = terminal_toggle_btn {
        right_items.push(term_btn.into_any_element());
    }
    right_items.push(theme_btn.into_any_element());
    right_items.push(settings_btn.into_any_element());

    let right_cluster = h_flex()
        .id("status-bar-right-items")
        .items_center()
        .flex_shrink_0()
        .gap(px(STATUS_BAR_ITEM_GAP))
        .children(right_items);

    let mut bar = StatusBar::new()
        .h(px(28.))
        .px(px(6.))
        .py_0()
        .border_t_0()
        .flex_shrink_0()
        .left(breadcrumbs);

    if let Some(proc_summary) = wb.process_status_text() {
        bar = bar.child(
            div()
                .text_xs()
                .min_w_0()
                .truncate()
                .text_color(muted_fg)
                .child(proc_summary),
        );
    }

    bar.right(right_cluster).into_any_element()
}

fn render_workspace_trust_control(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    wb.workspace_root_path()?;
    if wb.workspace_trust_state().is_trusted() {
        return None;
    }
    Some(
        status_text_button("status-workspace-trust")
            .icon(PinaraIcon::Lock)
            .label(tr!("panels.status_bar.trust_restricted_label"))
            .text_color(cx.theme().warning)
            .tooltip(tr!("panels.status_bar.trust_restricted_tooltip"))
            .on_click(cx.listener(|this, _, _, cx| {
                this.open_workspace_trust_modal(cx);
            }))
            .into_any_element(),
    )
}

fn push_embedded_status_items(
    items: &mut Vec<AnyElement>,
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) {
    let cfg = &wb.settings_ui.config;

    if cfg.embedded_module_enabled {
        let error_count = wb.build_panel.diagnostics.collection.error_count();
        let (serial_label, serial_tooltip, serial_connected, serial_warning) =
            wb.serial_status_summary();
        let serial_active = wb.results_tab == Some(ResultsTab::Serial);

        items.push(
            status_icon_button("status-cmake-summary", PinaraIcon::Chip)
                .when(
                    wb.sidebar_view_kind() == SidebarView::Cmake && wb.is_sidebar_visible(),
                    |b| b.bg(cx.theme().accent),
                )
                .tooltip(format!(
                    "{} (Ctrl+Shift+M)",
                    wb.cmake_project.status_bar_summary()
                ))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_cmake_project_panel(window, cx);
                }))
                .into_any_element(),
        );

        if let Some((probe_label, probe_tooltip, probe_warning)) =
            wb.status_bar_device_probe_summary()
        {
            let flash_active = wb.results_tab == Some(ResultsTab::Flash);
            let probe_btn = if let Some(label) = probe_label {
                let b = status_text_button("status-device-probe-summary")
                    .icon(PinaraIcon::Download)
                    .label(label);
                if probe_warning {
                    b.text_color(cx.theme().warning)
                } else {
                    b
                }
            } else {
                status_icon_button("status-device-probe-summary", PinaraIcon::Download)
            };
            items.push(
                probe_btn
                    .when(flash_active, |b| b.bg(cx.theme().accent))
                    .tooltip(probe_tooltip)
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.open_results_tab(ResultsTab::Flash, cx);
                    }))
                    .into_any_element(),
            );
        }

        let serial_btn = if let Some(label) = serial_label {
            let b = status_text_button("status-serial-summary")
                .icon(PinaraIcon::Serial)
                .label(label);
            if serial_connected {
                b.text_color(cx.theme().success)
            } else if serial_warning {
                b.text_color(cx.theme().warning)
            } else {
                b
            }
        } else {
            status_icon_button("status-serial-summary", PinaraIcon::Serial)
        };
        items.push(
            serial_btn
                .when(serial_active, |b| b.bg(cx.theme().accent))
                .tooltip(serial_tooltip)
                .on_click(cx.listener(|this, _, _window, cx| {
                    this.open_serial_panel(cx);
                }))
                .into_any_element(),
        );

        let diag_btn = if error_count > 0 {
            status_text_button("status-diagnostics-summary")
                .icon(PinaraIcon::Warning)
                .label(error_count.to_string())
                .text_color(cx.theme().danger)
        } else {
            status_icon_button("status-diagnostics-summary", PinaraIcon::Warning)
        };
        items.push(
            diag_btn
                .tooltip(wb.build_panel.diagnostics.status_bar_label())
                .on_click(cx.listener(|this, _, _window, cx| {
                    this.open_results_tab(ResultsTab::Problems, cx);
                }))
                .into_any_element(),
        );
    }

    if cfg.lsp_module_enabled {
        items.push(crate::panels::lsp_status::render_lsp_status_button(wb, cx));
    }
}

fn render_git_worktree_control(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    let snap = wb.git_panel.snapshot.as_ref()?;
    let label = snap.current_worktree_label()?;
    let worktrees = snap.worktrees.clone();
    let view = cx.entity();

    Some(
        status_text_button("status-git-worktree")
            .icon(PinaraIcon::Folder)
            .label(label)
            .tooltip(tr!("panels.status_bar.git_worktree_tooltip"))
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                menu = menu.item(PopupMenuItem::label(tr!(
                    "panels.status_bar.git_worktree_menu_title"
                )));
                for wt in &worktrees {
                    let v = view.clone();
                    let target = wt.path.clone();
                    let branch = wt.branch.as_deref().unwrap_or(&wt.head_short);
                    let item_label = if wt.is_main {
                        tr!("panels.status_bar.git_main_worktree", branch = branch)
                    } else {
                        format!("{} ({branch})", wt.name)
                    };
                    menu = menu.item(
                        PopupMenuItem::new(item_label)
                            .checked(wt.is_current)
                            .on_click(move |_, window, cx| {
                                v.update(cx, |this, cx| {
                                    this.open_folder(target.clone(), window, cx);
                                });
                            }),
                    );
                }
                menu
            })
            .into_any_element(),
    )
}

fn render_git_branch_control(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    let snap = wb.git_panel.snapshot.as_ref()?;
    let theme = cx.theme();
    let muted_fg = theme.muted_foreground;
    let hover_bg = theme.accent;
    let branch_label = snap.branch_display();
    let tracking = crate::panels::git::render_tracking_counts(snap.behind, snap.ahead, cx);
    let active_op = snap
        .operation
        .map(|op| tr!("panels.status_bar.git_active_op", op = op.label()));

    let trigger = status_text_button("status-git-branch").child(
        h_flex()
            .gap(px(3.))
            .items_center()
            .child(PinaraIcon::GitBranch.sized(12.5).text_color(muted_fg))
            .child(div().text_xs().child(branch_label))
            .children(tracking)
            .when_some(active_op, |row, op_text| {
                row.child(
                    div()
                        .text_size(px(11.))
                        .text_color(theme.warning)
                        .child(op_text),
                )
            })
            .child(PinaraIcon::ChevronDown.sized(10.).text_color(muted_fg)),
    );
    let _ = hover_bg;

    Some(crate::panels::git::render_git_branch_picker_popover(
        "status-git-branch-picker",
        Anchor::BottomLeft,
        trigger,
        wb,
        cx,
    ))
}

fn render_cursor_position_control(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    let tab = wb.active_tab_ref()?;
    let pos = tab.editor.cursor_position(cx);
    let (sel_chars, sel_lines) = tab.editor.selection_stats(cx);
    let text = if sel_chars == 0 {
        format!("{}:{}", pos.line + 1, pos.character + 1)
    } else if sel_lines <= 1 {
        tr!(
            "panels.status_bar.cursor_sel_chars",
            line = pos.line + 1,
            col = pos.character + 1,
            chars = sel_chars
        )
    } else {
        tr!(
            "panels.status_bar.cursor_sel_lines_chars",
            line = pos.line + 1,
            col = pos.character + 1,
            lines = sel_lines,
            chars = sel_chars
        )
    };
    Some(
        status_text_button("status-cursor-pos")
            .label(text)
            .tooltip(tr!("panels.status_bar.cursor_tooltip"))
            .on_click(cx.listener(|this, _, window, cx| {
                this.open_goto_line_bar(window, cx);
            }))
            .into_any_element(),
    )
}

fn render_eol_control(
    active_id: Option<DocumentId>,
    current_eol: Option<LineEnding>,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let eol_label = match current_eol {
        Some(LineEnding::Mixed) => "Mixed ⚠",
        Some(other) => other.label(),
        None => "-",
    };
    let Some(doc_id) = active_id else {
        return status_text_button("status-eol")
            .disabled(true)
            .label(eol_label)
            .into_any_element();
    };
    let view = cx.entity();
    status_text_button("status-eol")
        .label(eol_label)
        .tooltip(tr!("panels.status_bar.eol_tooltip"))
        .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
            let v_crlf = view.clone();
            let v_lf = view.clone();
            menu.item(PopupMenuItem::label(tr!(
                "panels.status_bar.eol_menu_title"
            )))
            .item(
                PopupMenuItem::new("CRLF (Windows \\r\\n)")
                    .checked(current_eol == Some(LineEnding::CrLf))
                    .on_click(move |_, _, cx| {
                        v_crlf.update(cx, |this, cx| {
                            this.set_tab_line_ending(doc_id, LineEnding::CrLf, cx);
                        });
                    }),
            )
            .item(
                PopupMenuItem::new("LF (Unix \\n)")
                    .checked(current_eol == Some(LineEnding::Lf))
                    .on_click(move |_, _, cx| {
                        v_lf.update(cx, |this, cx| {
                            this.set_tab_line_ending(doc_id, LineEnding::Lf, cx);
                        });
                    }),
            )
        })
        .into_any_element()
}

fn render_encoding_control(
    active_id: Option<DocumentId>,
    current_encoding: Option<TextEncoding>,
    is_untitled: bool,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let enc_label = current_encoding.map(|e| e.label()).unwrap_or("-");
    let Some(doc_id) = active_id else {
        return status_text_button("status-encoding")
            .disabled(true)
            .label(enc_label)
            .into_any_element();
    };
    let view = cx.entity();
    status_text_button("status-encoding")
        .label(enc_label)
        .tooltip(if is_untitled {
            tr!("panels.status_bar.encoding_tooltip_untitled")
        } else {
            tr!("panels.status_bar.encoding_tooltip")
        })
        .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
            if !is_untitled {
                menu = menu.item(PopupMenuItem::label(tr!(
                    "panels.status_bar.encoding_reopen_title"
                )));
                for &enc in TextEncoding::ALL_SUPPORTED {
                    let v = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(tr!(
                            "panels.status_bar.encoding_reopen_item",
                            encoding = enc.label()
                        ))
                        .checked(current_encoding == Some(enc))
                        .on_click(move |_, window, cx| {
                            v.update(cx, |this, cx| {
                                this.reopen_tab_with_encoding(doc_id, enc, false, window, cx);
                            });
                        }),
                    );
                }
                menu = menu.separator();
            }
            menu = menu.item(PopupMenuItem::label(tr!(
                "panels.status_bar.encoding_convert_title"
            )));
            for &enc in TextEncoding::ALL_SUPPORTED {
                let v = view.clone();
                menu = menu.item(
                    PopupMenuItem::new(tr!(
                        "panels.status_bar.encoding_convert_item",
                        encoding = enc.label()
                    ))
                    .checked(current_encoding == Some(enc))
                    .on_click(move |_, _, cx| {
                        v.update(cx, |this, cx| {
                            this.convert_tab_encoding(doc_id, enc, cx);
                        });
                    }),
                );
            }
            menu
        })
        .into_any_element()
}

fn render_indent_control(
    active_id: Option<DocumentId>,
    indent: Option<(u8, bool)>,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let (tab_width, insert_spaces) = indent.unwrap_or((4, true));
    let label = if insert_spaces {
        tr!("panels.status_bar.indent_spaces_label", width = tab_width)
    } else {
        tr!("panels.status_bar.indent_tabs_label", width = tab_width)
    };
    let Some(doc_id) = active_id else {
        return status_text_button("status-indent")
            .disabled(true)
            .label(label)
            .into_any_element();
    };
    let view = cx.entity();
    status_text_button("status-indent")
        .label(label)
        .tooltip(tr!("panels.status_bar.indent_tooltip"))
        .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
            let v_sp = view.clone();
            let v_tb = view.clone();
            menu = menu
                .item(PopupMenuItem::label(tr!(
                    "panels.status_bar.indent_mode_title"
                )))
                .item(
                    PopupMenuItem::new(tr!("panels.status_bar.indent_use_spaces"))
                        .checked(insert_spaces)
                        .on_click(move |_, _, cx| {
                            v_sp.update(cx, |this, cx| {
                                this.set_tab_indentation(doc_id, tab_width, true, cx);
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new(tr!("panels.status_bar.indent_use_tabs"))
                        .checked(!insert_spaces)
                        .on_click(move |_, _, cx| {
                            v_tb.update(cx, |this, cx| {
                                this.set_tab_indentation(doc_id, tab_width, false, cx);
                            });
                        }),
                )
                .separator()
                .item(PopupMenuItem::label(tr!(
                    "panels.status_bar.indent_width_title"
                )));
            for w in [2u8, 4, 8] {
                let v_w = view.clone();
                menu = menu.item(
                    PopupMenuItem::new(tr!("panels.status_bar.indent_width_item", width = w))
                        .checked(tab_width == w)
                        .on_click(move |_, _, cx| {
                            v_w.update(cx, |this, cx| {
                                this.set_tab_indentation(doc_id, w, insert_spaces, cx);
                            });
                        }),
                );
            }
            menu
        })
        .into_any_element()
}

#[inline(never)]
fn render_language_control(
    active_id: Option<DocumentId>,
    lang: Option<(&'static str, &'static str, bool)>,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let (lang_id, display, is_auto) = lang.unwrap_or(("plaintext", "-", true));
    let Some(doc_id) = active_id else {
        return status_text_button("status-language")
            .disabled(true)
            .label(display)
            .into_any_element();
    };
    let border_color = cx.theme().border;
    let view = cx.entity();
    let trigger = status_text_button("status-language")
        .label(display)
        .tooltip(tr!("panels.status_bar.language_tooltip"));

    Popover::new("status-language-popover")
        .anchor(Anchor::BottomLeft)
        .offset(px(5.))
        .appearance(true)
        .overlay_closable(true)
        .p(px(4.))
        .rounded(px(10.))
        .border_1()
        .border_color(border_color)
        .trigger(trigger)
        .content(move |_, _window, popover_cx| {
            let popover_entity = popover_cx.entity();
            let v = view.clone();
            v.update(popover_cx, |this, cx| {
                render_language_picker_popover_body(
                    this,
                    doc_id,
                    lang_id,
                    is_auto,
                    popover_entity,
                    cx,
                )
            })
        })
        .into_any_element()
}

#[inline(never)]
fn render_language_picker_popover_body(
    wb: &PinaraWorkbench,
    doc_id: DocumentId,
    lang_id: &'static str,
    is_auto: bool,
    popover_entity: Entity<PopoverState>,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let ui_font_family = theme.font_family.clone();
    let ui_font_weight = ui::resolved_ui_font_weight(&wb.settings_ui.config);
    let fg = theme.foreground;
    let muted_fg = theme.muted_foreground;
    let primary_fg = theme.primary;
    let border_color = theme.border;
    let hover_bg = theme.accent;

    let wb_entity = cx.entity();
    let wb_auto = wb_entity.clone();
    let pop_auto = popover_entity.clone();

    let auto_row = h_flex()
        .id("language-picker-auto")
        .w_full()
        .h(px(28.))
        .px(px(8.))
        .gap(px(5.))
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .cursor_pointer()
        .when(is_auto, |s| s.bg(hover_bg.opacity(0.45)))
        .hover(move |s| s.bg(hover_bg))
        .on_click(move |_, window, cx| {
            pop_auto.update(cx, |pstate, cx| pstate.dismiss(window, cx));
            wb_auto.update(cx, |this, cx| {
                this.set_tab_language_auto(doc_id, cx);
            });
        })
        .child(PinaraIcon::Sparkles.sized(13.5).text_color(if is_auto {
            primary_fg
        } else {
            muted_fg
        }))
        .child(
            div()
                .text_size(rems(12.5 / 16.0))
                .when(is_auto, |d| d.font_weight(FontWeight::MEDIUM))
                .text_color(fg)
                .child(tr!("panels.status_bar.language_auto")),
        );

    let mut list = v_flex().w_full().gap(px(1.));
    for (ix, spec) in ALL_LANGUAGES.iter().enumerate() {
        list = list.child(render_language_picker_row(
            ix,
            doc_id,
            spec.id,
            spec.display,
            spec.id == lang_id,
            is_auto,
            fg,
            muted_fg,
            primary_fg,
            hover_bg,
            wb_entity.clone(),
            popover_entity.clone(),
            cx,
        ));
    }

    v_flex()
        .id("language-picker-body")
        .w(rems(142.0 / 16.0))
        .font_family(ui_font_family)
        .font_weight(ui_font_weight)
        .child(auto_row)
        .child(
            div()
                .w_full()
                .px(px(6.))
                .py(px(3.))
                .child(div().w_full().h(px(1.)).bg(border_color)),
        )
        .child(
            v_flex()
                .id("language-picker-scroll")
                .w_full()
                .max_h(px(364.))
                .overflow_y_scrollbar()
                .child(list),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn render_language_picker_row(
    ix: usize,
    doc_id: DocumentId,
    spec_id: &'static str,
    spec_display: &'static str,
    is_selected: bool,
    is_auto: bool,
    fg: Hsla,
    muted_fg: Hsla,
    primary_fg: Hsla,
    hover_bg: Hsla,
    wb_entity: Entity<PinaraWorkbench>,
    popover_entity: Entity<PopoverState>,
    cx: &Context<PinaraWorkbench>,
) -> AnyElement {
    let icon = ui::language_type_icon(spec_id, cx);
    let check_color = if is_auto { muted_fg } else { primary_fg };

    h_flex()
        .id(("language-picker-row", ix))
        .w_full()
        .h(px(26.))
        .px(px(6.))
        .gap(px(6.))
        .items_center()
        .rounded(px(6.))
        .cursor_pointer()
        .when(is_selected, |s| {
            s.bg(hover_bg.opacity(if is_auto { 0.38 } else { 0.72 }))
        })
        .hover(move |s| s.bg(hover_bg))
        .on_click(move |_, window, cx| {
            popover_entity.update(cx, |pstate, cx| pstate.dismiss(window, cx));
            wb_entity.update(cx, |this, cx| {
                this.set_tab_language(doc_id, spec_id, cx);
            });
        })
        .child(icon)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(rems(12.5 / 16.0))
                .when(is_selected, |d| d.font_weight(FontWeight::MEDIUM))
                .text_color(fg)
                .truncate()
                .child(spec_display),
        )
        .when(is_selected, |row| {
            row.child(PinaraIcon::Check.sized(11.5).text_color(check_color))
        })
        .into_any_element()
}
