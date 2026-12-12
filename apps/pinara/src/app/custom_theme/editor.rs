use gpui_kit::component::{
    ActiveTheme as _,
    input::{InputEvent, InputState},
};
use gpui_kit::{App, AppContext as _, Context, Entity, Rgba, Subscription, Window};
use pinara_core::PinaraError;
use pinara_core::settings::custom_theme::normalize_color;

use super::*;

pub(crate) struct CustomThemeEditor {
    pub(crate) original: CustomTheme,
    pub(crate) inputs: [Entity<InputState>; 5],
    _subscriptions: Vec<Subscription>,
}

impl CustomThemeEditor {
    pub(super) fn theme(&self, cx: &App) -> Result<CustomTheme, PinaraError> {
        let values = self.inputs.each_ref().map(|input| input.read(cx).value());
        self.original
            .with_basic_colors(&values[0], &values[1], &values[2], &values[3], &values[4])
    }
}

impl PinaraWorkbench {
    pub(crate) fn edit_custom_theme(
        &mut self,
        id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.settings_ui.config_loaded || self.custom_theme_ui.busy() {
            return;
        }
        let original = match id {
            Some(id) => {
                let Some(theme) = self
                    .settings_ui
                    .config
                    .custom_themes
                    .themes
                    .iter()
                    .find(|theme| theme.id == id)
                    .cloned()
                else {
                    return;
                };
                theme
            }
            None => CustomTheme {
                id: String::new(),
                name: tr!("settings.custom_theme.new_name").into(),
                appearance: if cx.theme().is_dark() {
                    CustomThemeAppearance::Dark
                } else {
                    CustomThemeAppearance::Light
                },
                colors: Default::default(),
                tokens: Default::default(),
            },
        };
        let config = crate::ui::custom_theme::preview_config(
            &original,
            &self.settings_ui.config,
            original.appearance == CustomThemeAppearance::Dark,
            cx,
        );
        let highlight = config.highlight.as_ref();
        let hex = |color| format!("#{:08x}", u32::from(Rgba::from(color)));
        let values = [
            original.name.clone(),
            original
                .colors
                .get("editor.background")
                .cloned()
                .unwrap_or_else(|| {
                    hex(highlight
                        .and_then(|h| h.editor_background)
                        .unwrap_or(cx.theme().background))
                }),
            original
                .colors
                .get("editor.foreground")
                .cloned()
                .unwrap_or_else(|| {
                    hex(highlight
                        .and_then(|h| h.editor_foreground)
                        .unwrap_or(cx.theme().foreground))
                }),
            original
                .colors
                .get("button.background")
                .cloned()
                .or_else(|| config.colors.primary.as_deref().and_then(normalize_color))
                .unwrap_or_else(|| hex(cx.theme().primary)),
            original.tokens.get("comment").cloned().unwrap_or_else(|| {
                hex(highlight
                    .and_then(|h| h.syntax.style("comment"))
                    .and_then(|s| s.color)
                    .unwrap_or(cx.theme().muted_foreground))
            }),
        ];
        self.custom_theme_ui.cancel();
        let inputs = values.map(|value| {
            cx.new(|cx| {
                let mut input = InputState::new(window, cx);
                input.set_value(value, window, cx);
                input
            })
        });
        let subscriptions = inputs
            .iter()
            .map(|input| {
                cx.subscribe_in(input, window, |wb, _, event, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        wb.custom_theme_ui.preview = None;
                        wb.custom_theme_ui.notice = None;
                        cx.notify();
                    }
                })
            })
            .collect();
        inputs[0].update(cx, |input, cx| input.focus(window, cx));
        self.custom_theme_ui.editor = Some(CustomThemeEditor {
            original,
            inputs,
            _subscriptions: subscriptions,
        });
        cx.notify();
    }

    pub(crate) fn preview_custom_theme_edit(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &self.custom_theme_ui.editor else {
            return;
        };
        match editor.theme(cx) {
            Ok(theme) => {
                self.custom_theme_ui.preview = Some(theme);
                self.custom_theme_ui.notice = None;
            }
            Err(error) => {
                self.custom_theme_ui.preview = None;
                self.custom_theme_ui.notice = Some(error.to_string());
                self.notices.error(error.to_string());
            }
        }
        cx.notify();
    }
}

pub(super) fn save_edited_selection(
    library: &mut CustomThemeLibrary,
    preview: CustomTheme,
    original: Option<&CustomTheme>,
    appearance: Option<CustomThemeAppearance>,
    copy: bool,
) -> Result<String, String> {
    if !copy && let Some(original) = original {
        library
            .replace(original, preview.clone())
            .map_err(|error| error.to_string())?;
    }
    save_selection(library, preview, appearance, copy)
}
