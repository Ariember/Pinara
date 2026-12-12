use pinara_core::settings::{
    MAX_RULER_COLUMN, MAX_TABS, MAX_UI_ZOOM, MIN_UI_ZOOM, StartupView, VimClipboard, WhitespaceMode,
};

use super::*;
use crate::ui::palette;

fn row(
    item: SettingItem,
    changed: bool,
    restore: impl Fn(&mut AppSettings) + Copy + 'static,
    control: AnyElement,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let reset = changed.then(|| {
        render_reset_link("reset", cx, move |wb, window, cx| {
            wb.update_app_settings(restore, window, cx);
        })
    });
    render_setting_row(
        format!("row-{item:?}"),
        item.label(),
        item.description(),
        reset,
        control,
        cx,
    )
}

pub(super) fn toggle(
    item: SettingItem,
    current: bool,
    default: bool,
    set: fn(&mut AppSettings, bool),
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let switch = Switch::new("toggle").checked(current).on_click(cx.listener(
        move |wb, value: &bool, window, cx| {
            wb.update_app_settings(|cfg| set(cfg, *value), window, cx);
        },
    ));
    row(
        item,
        current != default,
        move |cfg| set(cfg, default),
        switch.into_any_element(),
        cx,
    )
}

fn choice<T: Copy + Eq + 'static>(
    item: SettingItem,
    current: T,
    default: T,
    choices: &'static [T],
    label: fn(T) -> &'static str,
    set: fn(&mut AppSettings, T),
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let wb = cx.entity();
    let control = settings_select_trigger("choice", label(current)).dropdown_menu_with_anchor(
        Anchor::TopRight,
        move |mut menu, _, _| {
            menu = ui::choice_menu(menu);
            for &value in choices {
                let wb = wb.clone();
                menu = menu.item(
                    PopupMenuItem::new(label(value))
                        .checked(value == current)
                        .on_click(move |_, window, cx| {
                            wb.update(cx, |wb, cx| {
                                wb.update_app_settings(|cfg| set(cfg, value), window, cx)
                            });
                        }),
                );
            }
            menu
        },
    );
    row(
        item,
        current != default,
        move |cfg| set(cfg, default),
        control.into_any_element(),
        cx,
    )
}

pub(super) fn render_row(
    item: SettingItem,
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let s = &wb.settings_ui.config;
    match item {
        SettingItem::AutoSave => choice(
            item,
            s.auto_save,
            AutoSaveMode::Off,
            &[
                AutoSaveMode::Off,
                AutoSaveMode::OnTabSwitch,
                AutoSaveMode::AfterDelay,
            ],
            AutoSaveMode::label,
            |s, v| s.auto_save = v,
            cx,
        ),
        SettingItem::VimClipboard => choice(
            item,
            s.vim_clipboard,
            VimClipboard::Explicit,
            &[
                VimClipboard::Explicit,
                VimClipboard::Yank,
                VimClipboard::Always,
            ],
            |mode| match mode {
                VimClipboard::Explicit => tr!("settings.preferences.vim_clip_explicit"),
                VimClipboard::Yank => tr!("settings.preferences.vim_clip_yank"),
                VimClipboard::Always => tr!("settings.preferences.vim_clip_always"),
            },
            |s, v| s.vim_clipboard = v,
            cx,
        ),
        SettingItem::StartupView => choice(
            item,
            s.startup_view,
            StartupView::Welcome,
            &[
                StartupView::Welcome,
                StartupView::NewFile,
                StartupView::Terminal,
            ],
            |v| match v {
                StartupView::Welcome => tr!("settings.preferences.welcome"),
                StartupView::NewFile => tr!("settings.preferences.new_file"),
                StartupView::Terminal => tr!("settings.preferences.terminal"),
            },
            |s, v| s.startup_view = v,
            cx,
        ),
        SettingItem::LightScheme => choice(
            item,
            s.light_scheme,
            Default::default(),
            palette::SCHEMES,
            palette::name,
            |s, v| {
                s.light_scheme = v;
                s.custom_themes.light = None;
            },
            cx,
        ),
        SettingItem::DarkScheme => choice(
            item,
            s.dark_scheme,
            Default::default(),
            palette::SCHEMES,
            palette::name,
            |s, v| {
                s.dark_scheme = v;
                s.custom_themes.dark = None;
            },
            cx,
        ),
        SettingItem::CursorMotion => {
            use pinara_core::settings::CursorMotion::*;
            choice(
                item,
                s.cursor_motion,
                Off,
                &[Off, Quick, Glide],
                |mode| match mode {
                    Off => tr!("settings.preferences.off"),
                    Quick => tr!("settings.preferences.motion_quick"),
                    Glide => tr!("settings.preferences.motion_glide"),
                },
                |s, mode| s.cursor_motion = mode,
                cx,
            )
        }
        SettingItem::BracketGuides => choice(
            item,
            s.bracket_guides.then_some(s.all_bracket_guides),
            None,
            &[None, Some(false), Some(true)],
            |scope| match scope {
                None => tr!("settings.preferences.off"),
                Some(false) => tr!("settings.preferences.current_scope"),
                Some(true) => tr!("settings.preferences.all"),
            },
            |s, scope| {
                s.bracket_guides = scope.is_some();
                s.all_bracket_guides = scope.unwrap_or_default();
            },
            cx,
        ),
        SettingItem::EditorCursorStyle => choice(
            item,
            s.editor_cursor_style,
            TerminalCursorStyle::Bar,
            &TerminalCursorStyle::ALL,
            TerminalCursorStyle::label,
            |s, v| s.editor_cursor_style = v,
            cx,
        ),
        SettingItem::RenderWhitespace => {
            use WhitespaceMode::*;
            choice(
                item,
                s.render_whitespace.then_some(s.whitespace_mode),
                None,
                &[
                    None,
                    Some(Leading),
                    Some(Trailing),
                    Some(Boundary),
                    Some(Selection),
                    Some(All),
                ],
                |mode| match mode {
                    None => tr!("settings.preferences.off"),
                    Some(All) => tr!("settings.preferences.all"),
                    Some(Leading) => tr!("settings.preferences.leading"),
                    Some(Trailing) => tr!("settings.preferences.trailing"),
                    Some(Selection) => tr!("settings.preferences.selection"),
                    Some(Boundary) => tr!("settings.preferences.boundary"),
                },
                |s, mode| {
                    s.render_whitespace = mode.is_some();
                    s.whitespace_mode = mode.unwrap_or_default();
                },
                cx,
            )
        }
        SettingItem::MaxTabs => {
            let value = s.max_tabs;
            let label = if value == 0 {
                tr!("settings.preferences.unlimited").to_string()
            } else {
                value.to_string()
            };
            let control = render_stepper(
                "max-tabs",
                label,
                value == 0,
                value >= MAX_TABS,
                |wb, w, cx| {
                    wb.update_app_settings(|s| s.max_tabs = s.max_tabs.saturating_sub(1), w, cx)
                },
                |wb, w, cx| wb.update_app_settings(|s| s.max_tabs += 1, w, cx),
                cx,
            );
            row(item, value != 0, |s| s.max_tabs = 0, control, cx)
        }
        SettingItem::UiZoom => {
            let value = s.ui_zoom_percent;
            let control = render_stepper(
                "zoom",
                format!("{value}%"),
                value <= MIN_UI_ZOOM,
                value >= MAX_UI_ZOOM,
                |wb, w, cx| wb.update_app_settings(|s| s.ui_zoom_percent -= 10, w, cx),
                |wb, w, cx| wb.update_app_settings(|s| s.ui_zoom_percent += 10, w, cx),
                cx,
            );
            row(item, value != 100, |s| s.ui_zoom_percent = 100, control, cx)
        }
        SettingItem::EditorRulers => {
            let control = div()
                .w(px(155.))
                .child(Input::new(&wb.settings_ui.ruler_input).small())
                .when(wb.settings_ui.invalid_rulers, |el| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .child(tr!("settings.preferences.invalid_rulers")),
                    )
                });
            row(
                item,
                !s.editor_rulers.is_empty(),
                |s| s.editor_rulers.clear(),
                control.into_any_element(),
                cx,
            )
        }
        _ => unreachable!("not a choice or numeric preference"),
    }
}

fn parse_columns(input: &str) -> Option<Vec<u16>> {
    if input.trim().is_empty() {
        return Some(vec![]);
    }
    input
        .split([',', '，'])
        .map(|v| {
            v.trim()
                .parse::<u16>()
                .ok()
                .filter(|n| (1..=MAX_RULER_COLUMN).contains(n))
        })
        .collect()
}

pub(super) fn ruler_input(
    window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> (Entity<InputState>, Subscription) {
    let input = cx.new(|cx| InputState::new(window, cx).placeholder("80, 120"));
    let sub = cx.subscribe_in(&input, window, |wb, field, event, window, cx| {
        if matches!(event, InputEvent::PressEnter { .. }) {
            if let Some(columns) = parse_columns(&field.read(cx).value()) {
                wb.update_app_settings(|s| s.editor_rulers = columns, window, cx);
                wb.settings_ui.sync_rulers(window, cx);
            } else {
                wb.settings_ui.invalid_rulers = true;
                cx.notify();
            }
        }
    });
    (input, sub)
}

impl SettingsModalState {
    pub(crate) fn sync_rulers(&mut self, window: &mut Window, cx: &mut Context<PinaraWorkbench>) {
        self.invalid_rulers = false;
        let value = self
            .config
            .editor_rulers
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        self.ruler_input
            .update(cx, |field, cx| field.set_value(value, window, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::parse_columns;
    #[test]
    fn ruler_input_rejects_the_whole_invalid_edit() {
        assert_eq!(parse_columns(" 80 ， 100,120 "), Some(vec![80, 100, 120]));
        assert_eq!(parse_columns(" "), Some(vec![]));
        for invalid in ["0", "80, 1001", "80,,90", "80,foo", "80,"] {
            assert_eq!(parse_columns(invalid), None);
        }
    }
}
