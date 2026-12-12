use super::*;
use crate::app::commands;

pub(crate) struct Recording {
    id: &'static str,
    label: &'static str,
    chord: String,
    error: Option<String>,
    _interceptor: Subscription,
}

impl PinaraWorkbench {
    pub(crate) fn record_shortcut(
        &mut self,
        id: &'static str,
        label: &'static str,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity().downgrade();
        let owner = window.window_handle().window_id();
        let interceptor = cx.intercept_keystrokes(move |event, window, cx| {
            if owner != window.window_handle().window_id() {
                return;
            }
            let _ = view.update(cx, |wb, cx| {
                if !wb.settings_ui.open || wb.settings_ui.active_page != SettingsPage::Shortcuts {
                    return;
                }
                let Some(rec) = wb.settings_ui.recording.as_mut() else {
                    return;
                };
                cx.stop_propagation();
                let key = &event.keystroke;
                if key.key == "escape" {
                    wb.settings_ui.recording = None;
                } else if !key.is_modifier_key() {
                    if rec.chord.contains(' ') || (rec.error.is_some() && rec.chord != "ctrl-k") {
                        rec.chord.clear();
                    }
                    if !rec.chord.is_empty() {
                        rec.chord.push(' ');
                    }
                    rec.chord.push_str(&key.unparse(cx.platform_info().os));
                    rec.error = commands::check_shortcut(id, &rec.chord, cx).err();
                }
                cx.notify();
            });
        });
        self.settings_ui.recording = Some(Recording {
            id,
            label,
            chord: String::new(),
            error: None,
            _interceptor: interceptor,
        });
        cx.notify();
    }

    pub(crate) fn apply_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(recording) = self.settings_ui.recording.as_ref() else {
            return;
        };
        if recording.chord.is_empty() {
            return;
        }
        let id = recording.id;
        let Ok(key) = commands::check_shortcut(id, &recording.chord, cx) else {
            return;
        };
        self.settings_ui.recording = None;
        self.update_app_settings(
            |s| {
                s.keybindings.insert(id.into(), key);
            },
            window,
            cx,
        );
    }
}

#[inline(never)]
pub(super) fn entry_control(
    entry: ShortcutEntry,
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let Some(id) = entry.id else {
        return Kbd::label(entry.keys).into_any_element();
    };
    let customized = wb.settings_ui.config.keybindings.contains_key(id);
    let assigned = !entry.keys.is_empty();
    let key_label = if assigned {
        entry.keys
    } else {
        tr!("settings.keys.unbound").to_owned()
    };
    h_flex()
        .gap_2()
        .when(customized, |row| {
            row.child(render_reset_link("key-reset", cx, move |wb, window, cx| {
                wb.settings_ui.recording = None;
                wb.update_app_settings(
                    |s| {
                        s.keybindings.remove(id);
                    },
                    window,
                    cx,
                );
            }))
        })
        .child(
            div()
                .id("key-record")
                .cursor_pointer()
                .on_click(cx.listener(move |wb, _, window, cx| {
                    wb.record_shortcut(id, entry.label, window, cx)
                }))
                .child(Kbd::label(key_label)),
        )
        .child(
            Button::new("key-edit")
                .ghost()
                .xsmall()
                .label(tr!("settings.keys.record"))
                .on_click(cx.listener(move |wb, _, window, cx| {
                    wb.record_shortcut(id, entry.label, window, cx)
                })),
        )
        .into_any_element()
}

#[inline(never)]
pub(super) fn recording_bar(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    let Some(rec) = wb.settings_ui.recording.as_ref() else {
        if wb.settings_ui.config.keybindings.is_empty() {
            return None;
        }
        return Some(
            h_flex()
                .mx(px(20.))
                .mb_2()
                .gap_2()
                .when(commands::invalid_shortcuts(cx), |row| {
                    row.child(div().text_xs().child(tr!("settings.keys.ignored")))
                })
                .child(
                    Button::new("reset-shortcuts")
                        .small()
                        .ghost()
                        .label(tr!("settings.keys.restore_all"))
                        .on_click(cx.listener(|wb, _, window, cx| {
                            wb.update_app_settings(|s| s.keybindings.clear(), window, cx)
                        })),
                )
                .into_any_element(),
        );
    };
    let id = rec.id;
    let note = rec
        .error
        .clone()
        .unwrap_or_else(|| tr!("settings.keys.press").to_owned());
    let disabled = rec.chord.is_empty() || rec.error.is_some();
    let buttons = h_flex()
        .gap_2()
        .flex_wrap()
        .child(
            Button::new("confirm-shortcut")
                .small()
                .primary()
                .disabled(disabled)
                .label(tr!("settings.keys.confirm"))
                .on_click(cx.listener(|wb, _, window, cx| wb.apply_shortcut(window, cx))),
        )
        .child(
            Button::new("clear-shortcut")
                .small()
                .ghost()
                .label(tr!("settings.keys.clear"))
                .on_click(cx.listener(move |wb, _, window, cx| {
                    wb.settings_ui.recording = None;
                    wb.update_app_settings(
                        |s| {
                            s.keybindings.insert(id.into(), String::new());
                        },
                        window,
                        cx,
                    );
                })),
        )
        .child(
            Button::new("cancel-shortcut")
                .small()
                .ghost()
                .label(tr!("settings.keys.cancel"))
                .on_click(cx.listener(|wb, _, _, cx| {
                    wb.settings_ui.recording = None;
                    cx.notify();
                })),
        )
        .into_any_element();
    Some(
        v_flex()
            .mx(px(20.))
            .mb_2()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(rec.label)
                    .when(!rec.chord.is_empty(), |row| {
                        row.child(Kbd::label(commands::display_key(&rec.chord)))
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .when(rec.error.is_some(), |v| v.text_color(cx.theme().danger))
                    .child(note),
            )
            .child(buttons)
            .into_any_element(),
    )
}
