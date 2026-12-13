use super::*;
use gpui_kit::component::WindowExt as _;
use gpui_kit::{HitboxBehavior, ScrollDelta, ScrollEvent, canvas};
use pinara_core::{DEFAULT_EDITOR_FONT_SIZE, MAX_EDITOR_FONT_SIZE, MIN_EDITOR_FONT_SIZE};

impl PinaraWorkbench {
    pub(crate) fn toggle_active_tab_readonly(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.tab_strip.active_id() {
            self.toggle_editor_locks(Some(id), cx);
        }
    }

    pub(super) fn toggle_editor_locks(&mut self, only: Option<DocumentId>, cx: &mut Context<Self>) {
        if self.tabs.is_empty() {
            return;
        }
        let editors: Vec<_> = self
            .tabs
            .values_mut()
            .filter(|tab| {
                only.is_none_or(|id| tab.meta.id == id) && !tab.meta.disk_metadata.read_only
            })
            .collect();
        if editors.is_empty() {
            self.report_warning(pinara_core::tr!("workbench.actions.disk_file_readonly").into());
        } else if editors.iter().any(|tab| tab.editor.is_composing(cx)) {
            self.report_warning(pinara_core::tr!("workbench.commands.readonly_composing").into());
        } else {
            let lock = editors.iter().any(|tab| !tab.editor.is_manual_readonly());
            for tab in editors {
                if lock {
                    tab.delayed_save = None;
                }
                tab.editor.set_manual_readonly(lock, cx);
            }
            self.report_success(
                match (only, lock) {
                    (Some(_), true) => pinara_core::tr!("workbench.actions.tab_locked_readonly"),
                    (Some(_), false) => pinara_core::tr!("workbench.actions.tab_unlocked_readonly"),
                    (None, true) => pinara_core::tr!("workbench.commands.all_locked"),
                    (None, false) => pinara_core::tr!("workbench.commands.all_unlocked"),
                }
                .to_owned(),
            );
        }
        cx.notify();
    }

    pub(super) fn sync_modal_editor_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_kit::Focusable as _;

        let modal = self.workbench_modal_open();
        if !modal && self.modal_return_editor.is_none() {
            return;
        }
        let Some(tab) = self.active_tab() else {
            self.modal_return_editor = None;
            return;
        };
        let id = tab.meta.id;
        let editor = tab.editor.entity().read(cx).focus_handle(cx);
        if modal {
            // Native input and paste bypass the workbench shortcut context.
            if editor.is_focused(window) {
                self.modal_return_editor = Some(id);
                self.workbench_focus.focus(window, cx);
            }
        } else if self.modal_return_editor.take() == Some(id)
            && self.workbench_focus.is_focused(window)
        {
            editor.focus(window, cx);
        }
    }

    pub(super) fn workbench_modal_open(&self) -> bool {
        self.settings_ui.open
            || self.is_code_graph_open()
            || self.ssh.dialog.is_some()
            || self.is_quick_open()
            || self.workspace_trust_modal.is_some()
            || self.is_probe_picker_modal_open()
            || self.is_flash_config_open()
            || self.is_stlink_maintenance_modal_open()
            || self.editor_context.history_modal_open
            || self.editor_context.bookmarks_modal_open
            || self.git_panel.modal.is_some()
            || self.git_panel.comparison.is_some()
            || self.save_as_prompt_open
    }

    pub(super) fn editor_overlay_open(&self, window: &mut Window, cx: &mut App) -> bool {
        self.pending_close.is_some()
            || self.workbench_modal_open()
            || window.has_active_dialog(cx)
            || window.has_active_sheet(cx)
    }

    pub(super) fn inspect_untitled_paste(
        &self,
        id: DocumentId,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.settings_ui.config.detect_language_on_paste {
            return;
        }
        let Some(tab) = self.tabs.get(&id) else {
            return;
        };
        if !tab.meta.is_untitled
            || !tab.editor.is_language_auto()
            || tab.editor.is_composing(cx)
            || tab.is_readonly()
            || tab.editor.entity().read(cx).text().chars().next().is_some()
        {
            return;
        }
        // Let GPUI perform its normal paste first. Inspect the inserted text once.
        cx.defer_in(window, move |wb, _, cx| {
            let Some(tab) = wb.tabs.get_mut(&id) else {
                return;
            };
            if !tab.meta.is_untitled || !tab.editor.is_language_auto() {
                return;
            }
            let sample: String = tab
                .editor
                .entity()
                .read(cx)
                .text()
                .chars()
                .take(16 * 1024)
                .collect();
            if let Some(language) = edit_commands::paste_language::detect(&sample)
                && tab.editor.language_id() != language
            {
                tab.editor.set_untitled_language(language, cx);
                wb.outline_panel.invalidate();
                cx.notify();
            }
        });
    }

    /// Long documents consume wheel events during the bubble phase.
    pub(super) fn editor_wheel_layer(cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity().downgrade();
        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |_, hitbox, window, _| {
                window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                    if !phase.capture()
                        || !event.modifiers.control
                        || !hitbox.should_handle_scroll(window)
                    {
                        return;
                    }
                    let _ = view.update(cx, |wb, cx| {
                        if !wb.settings_ui.config.wheel_zoom || wb.settings_ui.open {
                            return;
                        }
                        let delta = match event.delta {
                            ScrollDelta::Lines(lines) if lines.y == 0. => return,
                            ScrollDelta::Lines(lines) => lines.y.signum(),
                            ScrollDelta::Pixels(delta) => {
                                wb.zoom_remainder += f32::from(delta.y) / 48.;
                                let whole = wb.zoom_remainder.trunc();
                                wb.zoom_remainder -= whole;
                                whole
                            }
                        };
                        if delta != 0. {
                            wb.zoom_editor(Some(delta as i16), window, cx);
                        }
                        cx.stop_propagation();
                    });
                });
            },
        )
        .absolute()
        .inset_0()
        .size_full()
        .into_any_element()
    }

    pub(super) fn zoom_editor(
        &mut self,
        step: Option<i16>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.settings_ui.config.editor_font_size;
        let next = step
            .map_or(DEFAULT_EDITOR_FONT_SIZE, |delta| {
                current.saturating_add_signed(delta)
            })
            .clamp(MIN_EDITOR_FONT_SIZE, MAX_EDITOR_FONT_SIZE);
        if next != current {
            self.update_app_settings(|s| s.editor_font_size = next, window, cx);
        }
    }

    pub(super) fn schedule_delayed_save(
        &mut self,
        doc_id: DocumentId,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings_ui.config.auto_save != AutoSaveMode::AfterDelay {
            return;
        }
        let Some(tab) = self.tabs.get_mut(&doc_id) else {
            return;
        };
        let version = tab.meta.version;
        let path = tab.meta.path_key.clone();
        let delay = cx.background_executor().timer(Duration::from_secs(1));
        // Replacing this task cancels the prior timer. Closing the document drops it.
        tab.delayed_save = Some(cx.spawn_in(window, async move |this, window| {
            delay.await;
            let _ = this.update_in(window, |wb, window, cx| {
                if wb.settings_ui.config.auto_save == AutoSaveMode::AfterDelay
                    && wb
                        .tabs
                        .get(&doc_id)
                        .is_some_and(|tab| tab.meta.version == version && tab.meta.path_key == path)
                {
                    wb.autosave_document(doc_id, window, cx);
                }
            });
        }));
    }

    pub(super) fn autosave_document(
        &mut self,
        doc_id: DocumentId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(&doc_id) else {
            return;
        };
        if self.workspace_replace_blocks_autosave(doc_id)
            || tab.comparison.blocks_auto_save(&tab.meta)
            || tab.meta.is_untitled
            || !tab.meta.is_dirty()
            || tab.is_saving
            || tab.pending_reload.is_some()
            || tab.meta.external_change_kind.is_active()
            || tab.is_readonly()
            || tab.editor.is_composing(cx)
            || self.pending_close.is_some()
            || self.format_tasks.contains_key(&doc_id)
        {
            return;
        }
        self.save_document(doc_id, false, window, cx);
    }
}
