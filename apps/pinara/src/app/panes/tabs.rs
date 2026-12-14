use super::*;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::{ClickEvent, ElementId, EntityId, MouseButton};

#[derive(Clone)]
struct DraggedEditorTab {
    workbench: EntityId,
    doc_id: DocumentId,
    label: String,
}

impl Render for DraggedEditorTab {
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

impl PinaraWorkbench {
    #[inline(never)]
    pub(super) fn render_document_tabs(
        &self,
        pane_id: Option<u64>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let warning_fg = theme.warning;
        let tab_active_bg = theme.tab_active;
        let tab_active_fg = theme.tab_active_foreground;
        let tab_fg = theme.tab_foreground;
        let tab_hover_bg = theme.secondary;
        let transparent = theme.transparent;

        let pane = pane_id.and_then(|id| self.panes.model.group(id));
        let active_id = pane
            .and_then(|pane| pane.active)
            .or_else(|| self.tab_strip.active_id());
        let target_pane = pane_id.unwrap_or(self.panes.model.focused);
        let full_names = self.settings_ui.config.full_tab_names;
        let tab_labels = self.tab_strip.display_labels();
        let tab_records: Vec<(DocumentId, String, bool, bool, bool, bool, bool)> = tab_labels
            .into_iter()
            .filter(|(id, _)| pane.is_none_or(|pane| pane.tabs.contains(id)))
            .map(|(id, label)| {
                let (dirty, ext_changed, has_diff, is_untitled, is_git_diff) = self
                    .tabs
                    .get(&id)
                    .map(|t| {
                        (
                            t.meta.is_dirty(),
                            t.meta.external_change_detected,
                            t.disk_snapshot.is_some(),
                            t.meta.is_untitled,
                            t.git_diff.is_some(),
                        )
                    })
                    .unwrap_or((false, false, false, false, false));
                (
                    id,
                    label,
                    dirty,
                    ext_changed,
                    has_diff,
                    is_untitled,
                    is_git_diff,
                )
            })
            .collect();

        let scroll_handle = pane
            .map(|pane| pane.scroll.clone())
            .unwrap_or_else(|| self.tab_scroll_handle.clone());

        let tabs_ui = tab_records.into_iter().enumerate().map(
            |(ix, (doc_id, label, dirty, ext_changed, has_diff, is_untitled, is_git_diff))| {
                let is_active = active_id == Some(doc_id);
                let pinned = self.panes.model.pinned.contains(&doc_id);
                let preview = self.panes.previews.contains(&doc_id) && !dirty;
                let show_dirty = self.settings_ui.config.show_dirty_indicator;
                let tab_ref = self.tabs.get(&doc_id);
                let tooltip = if let Some(file) = self.ssh.files.get(&doc_id) {
                    format!("SSH {} · {}", file.host.address(), file.path)
                } else if let Some(git_diff) = tab_ref.and_then(|t| t.git_diff.as_ref()) {
                    let left = tab_ref
                        .and_then(|t| t.comparison_label.as_deref())
                        .unwrap_or("Git HEAD");
                    let right = tab_ref
                        .and_then(|t| t.comparison_right_label.as_deref())
                        .unwrap_or("");
                    if right.is_empty() {
                        git_diff.display_path.clone()
                    } else {
                        format!("{} ({left} → {right})", git_diff.display_path)
                    }
                } else {
                    tab_ref
                        .map(|tab| tab.meta.path.display().to_string())
                        .unwrap_or_default()
                };
                let drag = DraggedEditorTab { workbench: cx.entity().entity_id(), doc_id, label: label.clone() };
                let icon_name = tab_ref
                    .and_then(|t| t.git_diff.as_ref())
                    .and_then(|d| d.abs_path.file_name())
                    .and_then(|s| s.to_str())
                    .unwrap_or(&label);
                let icon = ui::file_type_icon(icon_name, cx);
                let display_label: SharedString = if has_diff && !is_git_diff {
                    pinara_core::tr!("workbench.window.tab_diff_label", label = label).into()
                } else {
                    label.into()
                };

                let view_click = cx.entity();
                let view_close = cx.entity();
                let view_menu = cx.entity();
                let click_scroll = scroll_handle.clone();

                h_flex()
                    .id(("editor-tab", doc_id.0))
                    .test_support()
                    .h(px(28.))
                    .when(!full_names, |tab| tab.max_w(px(180.)))
                    .flex_shrink_0()
                    .items_center()
                    .gap_1p5()
                    .pl(px(9.))
                    .pr(px(5.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .overflow_hidden()
                    .text_sm()
                    .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                    .on_drag(drag, |drag, _, _, cx| cx.new(|_| drag.clone()))
                    .drag_over::<DraggedEditorTab>(move |style, _, _, _| style.bg(tab_hover_bg))
                    .on_drop(cx.listener(move |wb, drag: &DraggedEditorTab, window, cx| {
                        cx.stop_propagation();
                        if drag.workbench == cx.entity().entity_id() {
                            wb.move_pane_tab(drag.doc_id, target_pane, Some(doc_id), window, cx);
                        }
                    }))
                    .on_mouse_down(MouseButton::Middle, cx.listener(move |wb, _, window, cx| {
                        cx.stop_propagation();
                        wb.request_close_tab(doc_id, window, cx);
                    }))
                    .when(is_active, |tab| {
                        tab.bg(tab_active_bg).text_color(tab_active_fg)
                    })
                    .when(!is_active, |tab| {
                        tab.bg(transparent)
                            .text_color(tab_fg)
                            .hover(move |style| style.bg(tab_hover_bg).text_color(tab_active_fg))
                    })
                    .child(div().flex_shrink_0().child(icon))
                    .when(pinned, |tab| tab.child(PinaraIcon::Bookmark.sized(11.)))
                    .child(
                        div()
                            .flex_auto()
                            .min_w_0()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .when(preview, |label| label.italic())
                            .child(display_label),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1()
                            .when(ext_changed, |row| {
                                row.child(div().text_xs().text_color(warning_fg).child("!"))
                            })
                            .when(dirty && show_dirty, |row| {
                                row.child(div().text_xs().text_color(warning_fg).child("●"))
                            })
                            .child(
                                Button::new(("close-tab", doc_id.0))
                                    .ghost()
                                    .with_size(px(ui::ICON_BTN_TINY))
                                    .icon(PinaraIcon::Close)
                                    .tooltip(pinara_core::tr!("workbench.panes.close_tab"))
                                    .on_click(move |_, window, cx| {
                                        cx.stop_propagation();
                                        view_close.update(cx, |this, cx| {
                                            this.request_close_tab(doc_id, window, cx);
                                        });
                                    }),
                            ),
                    )
                    .on_click(move |event, window, cx| {
                        cx.stop_propagation();
                        click_scroll.scroll_to_item(ix);
                        view_click.update(cx, |this, cx| {
                            this.panes.model.finish_recent_cycle();
                            let double = matches!(event, ClickEvent::Mouse(event) if event.down.click_count == 2);
                            if double && this.panes.previews.contains(&doc_id) {
                                this.promote_pane_preview(doc_id);
                                this.activate_tab(doc_id, window, cx);
                            } else if double && this.settings_ui.config.close_tab_on_double_click {
                                this.request_close_tab(doc_id, window, cx);
                            } else {
                                this.close_tool_settings(window, cx);
                                this.activate_tab(doc_id, window, cx);
                            }
                        });
                    })
                    .context_menu(move |menu, _window, _cx| {
                        let v_save = view_menu.clone();
                        let v_save_as = view_menu.clone();
                        let v_diff = view_menu.clone();
                        let v_reload = view_menu.clone();
                        let v_pin = view_menu.clone();
                        let v_keep = view_menu.clone();

                        let mut menu = menu.item(
                            PopupMenuItem::new(pinara_core::tr!("workbench.window.menu_save"))
                                .disabled(is_git_diff)
                                .on_click(move |_, window, cx| {
                                    v_save.update(cx, |this, cx| {
                                        this.save_document(doc_id, false, window, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new(pinara_core::tr!(
                                "workbench.window.menu_save_as_dots"
                            ))
                            .disabled(is_git_diff)
                            .on_click(move |_, window, cx| {
                                v_save_as.update(cx, |this, cx| {
                                    this.prompt_save_as_for_tab(doc_id, None, false, window, cx);
                                });
                            }),
                        )
                        .item(
                            PopupMenuItem::new(if has_diff {
                                pinara_core::tr!("workbench.window.tooltip_close_diff")
                            } else {
                                pinara_core::tr!("workbench.window.tooltip_diff_with_disk")
                            })
                            .disabled(is_untitled && !has_diff)
                            .on_click(move |_, window, cx| {
                                v_diff.update(cx, |this, cx| {
                                    if is_git_diff {
                                        this.request_close_tab(doc_id, window, cx);
                                    } else if has_diff {
                                        if let Some(tab) = this.tabs.get_mut(&doc_id) {
                                            tab.set_comparison(None);
                                        }
                                        cx.notify();
                                    } else {
                                        this.compare_tab_with_disk(doc_id, window, cx);
                                    }
                                });
                            }),
                        )
                        .item(
                            PopupMenuItem::new(pinara_core::tr!(
                                "workbench.window.menu_reload_from_disk"
                            ))
                            .disabled(is_untitled)
                            .on_click(move |_, window, cx| {
                                v_reload.update(cx, |this, cx| {
                                    if let Some(tab) = this.tabs.get(&doc_id) {
                                        this.reopen_tab_with_encoding(
                                            doc_id,
                                            tab.meta.encoding,
                                            false,
                                            window,
                                            cx,
                                        );
                                    }
                                });
                            }),
                        )
                        .separator()
                        .when(preview, |menu| menu.item(
                            PopupMenuItem::new(PaneCommand::KeepPreview.label())
                                .on_click(move |_, _, cx| {
                                    v_keep.update(cx, |wb, cx| {
                                        wb.promote_pane_preview(doc_id);
                                        cx.notify();
                                    });
                                })
                        ))
                        .item(PopupMenuItem::new(if pinned {
                            pinara_core::tr!("workbench.panes.unpin_tab")
                        } else {
                            pinara_core::tr!("workbench.panes.pin_tab")
                        }).on_click(move |_, _, cx| {
                            v_pin.update(cx, |wb, cx| wb.toggle_pane_tab_pin(doc_id, cx));
                        }))
                        .separator();
                            for command in [PaneCommand::SplitRight, PaneCommand::SplitDown,
                                PaneCommand::CloseTab, PaneCommand::CloseOthers, PaneCommand::CloseLeft,
                                PaneCommand::CloseRight, PaneCommand::CloseSaved, PaneCommand::CloseAll,
                                PaneCommand::ReopenClosed, PaneCommand::CopyFileName,
                                PaneCommand::CopyAbsolutePath, PaneCommand::CopyRelativePath,
                                PaneCommand::RevealInTree] {
                                let view = view_menu.clone();
                                let path_action = matches!(command, PaneCommand::CopyFileName | PaneCommand::CopyAbsolutePath | PaneCommand::CopyRelativePath | PaneCommand::RevealInTree);
                                menu = menu.item(PopupMenuItem::new(command.label()).disabled(path_action && is_untitled && !is_git_diff).on_click(move |_, window, cx| {
                                    view.update(cx, |wb, cx| {
                                        if matches!(command, PaneCommand::CopyFileName | PaneCommand::CopyAbsolutePath | PaneCommand::CopyRelativePath) {
                                            wb.copy_pane_tab_path(doc_id, command, cx);
                                        } else if command == PaneCommand::RevealInTree {
                                            let target = wb.tabs.get(&doc_id).and_then(|tab| {
                                                if let Some(git_diff) = &tab.git_diff {
                                                    Some(git_diff.abs_path.clone())
                                                } else if !tab.meta.is_untitled {
                                                    Some(tab.meta.path.clone())
                                                } else {
                                                    None
                                                }
                                            });
                                            if let Some(path) = target {
                                                wb.reveal_path_in_tree(path, window, cx);
                                            }
                                        } else if matches!(command, PaneCommand::SplitRight | PaneCommand::SplitDown) {
                                            wb.activate_tab(doc_id, window, cx);
                                            command.run(wb, window, cx);
                                        } else if command == PaneCommand::ReopenClosed {
                                            command.run(wb, window, cx);
                                        } else {
                                            wb.close_pane_tabs(command, doc_id, window, cx);
                                        }
                                    });
                                }));
                            }
                        menu
                    })
            },
        );

        let strip_id: ElementId = pane_id.map_or_else(
            || "editor-tabs".into(),
            |id| ("pane-editor-tabs", id).into(),
        );
        let viewport_id: ElementId = pane_id.map_or_else(
            || "editor-tabs-viewport".into(),
            |id| ("pane-editor-tabs-viewport", id).into(),
        );
        let scroll_id: ElementId = pane_id.map_or_else(
            || "editor-tabs-scroll".into(),
            |id| ("pane-editor-tabs-scroll", id).into(),
        );
        h_flex()
            .id(strip_id)
            .test_support()
            .min_w(px(80.))
            .max_w_full()
            .flex_1()
            .occlude()
            .on_click(cx.listener(move |wb, event, window, cx| {
                if wb.settings_ui.config.new_file_on_double_click
                    && matches!(event, ClickEvent::Mouse(event) if event.down.click_count == 2)
                {
                    cx.stop_propagation();
                    wb.focus_editor_pane(target_pane, window, cx);
                    wb.new_untitled_tab(window, cx);
                }
            }))
            .on_drop(cx.listener(move |wb, drag: &DraggedEditorTab, window, cx| {
                cx.stop_propagation();
                if drag.workbench == cx.entity().entity_id() {
                    wb.move_pane_tab(drag.doc_id, target_pane, None, window, cx);
                }
            }))
            .items_center()
            .gap_1()
            .px(px(4.))
            .child(
                h_flex()
                    .id(viewport_id)
                    .relative()
                    .min_w_0()
                    .flex_shrink(1.)
                    .overflow_x_hidden()
                    .child(
                        h_flex()
                            .id(scroll_id)
                            .min_w_0()
                            .items_center()
                            .gap(px(4.))
                            .overflow_x_scroll()
                            .track_scroll(&scroll_handle)
                            .occlude()
                            .children(tabs_ui),
                    )
                    .child(ScrollableMask::vertical_wheel(&scroll_handle)),
            )
            .into_any_element()
    }

    #[inline(never)]
    pub(super) fn render_pane_title(&self, cx: &mut Context<Self>) -> AnyElement {
        let model = &self.panes.model;
        let index = model
            .groups
            .iter()
            .position(|pane| pane.id == model.focused)
            .unwrap_or(0);
        h_flex()
            .gap_2()
            .px_2()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(PinaraIcon::SplitView.sized(13.))
            .child(pinara_core::tr!(
                "workbench.panes.group_title",
                index = index + 1,
                total = model.groups.len()
            ))
            .into_any_element()
    }

    #[inline(never)]
    pub(super) fn render_pane_header(&self, pane_id: u64, cx: &mut Context<Self>) -> AnyElement {
        let view_menu = cx.entity();
        let view_new = cx.entity();
        let tabs = self.render_document_tabs(Some(pane_id), cx);
        h_flex()
            .w_full()
            .min_w_0()
            .h(px(34.))
            .gap_1()
            .pr_1()
            .child(tabs)
            .child(
                Button::new(("pane-new-tab", pane_id))
                    .ghost()
                    .with_size(px(ui::ICON_BTN_TINY))
                    .icon(PinaraIcon::Plus)
                    .tooltip(pinara_core::tr!("workbench.window.menu_new_untitled"))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        view_new.update(cx, |wb, cx| {
                            wb.focus_editor_pane(pane_id, window, cx);
                            wb.new_untitled_tab(window, cx);
                        });
                    }),
            )
            .child(
                Button::new(("pane-actions", pane_id))
                    .ghost()
                    .with_size(px(ui::ICON_BTN_TINY))
                    .icon(PinaraIcon::More)
                    .tooltip(pinara_core::tr!("workbench.panes.group_menu"))
                    .dropdown_menu(move |menu, _, _| {
                        let mut menu = menu;
                        for command in [
                            PaneCommand::SplitRight,
                            PaneCommand::SplitDown,
                            PaneCommand::NextPane,
                            PaneCommand::PreviousPane,
                            PaneCommand::ExpandPane,
                            PaneCommand::MergeAll,
                            PaneCommand::ClosePane,
                        ] {
                            let view = view_menu.clone();
                            menu = menu.item(PopupMenuItem::new(command.label()).on_click(
                                move |_, window, cx| {
                                    view.update(cx, |wb, cx| {
                                        wb.focus_editor_pane(pane_id, window, cx);
                                        command.run(wb, window, cx);
                                    });
                                },
                            ));
                        }
                        menu
                    }),
            )
            .into_any_element()
    }
}
