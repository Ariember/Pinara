use super::*;

use crate::editor::typography::{EditorTypography, configured_font};
use crate::panels::terminal::typography::TerminalTypography;
use pinara_core::settings::{MAX_EDITOR_LINE_HEIGHT_PERCENT, MIN_EDITOR_LINE_HEIGHT_PERCENT};

const PREVIEW_CODE: &str =
    "if (sensor->ready && sample_count <= 8) {\n    buffer[index++] = sensor->value;\n}";

#[cfg(test)]
#[path = "tests/typography.rs"]
mod tests;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum FontTarget {
    #[default]
    Interface,
    Editor,
    Terminal,
}

impl FontTarget {
    pub fn family(self, settings: &AppSettings) -> &Option<String> {
        match self {
            Self::Interface => &settings.ui_font_family,
            Self::Editor => &settings.editor_font_family,
            Self::Terminal => &settings.terminal_font_family,
        }
    }

    pub fn set_family(self, settings: &mut AppSettings, family: Option<String>) {
        match self {
            Self::Interface => settings.ui_font_family = family,
            Self::Editor => settings.editor_font_family = family,
            Self::Terminal => settings.terminal_font_family = family,
        }
    }

    fn weight(self, settings: &AppSettings) -> u16 {
        match self {
            Self::Interface => settings.ui_font_weight,
            Self::Editor => settings.editor_font_weight,
            Self::Terminal => settings.terminal_font_weight,
        }
    }

    fn set_weight(self, settings: &mut AppSettings, weight: u16) {
        match self {
            Self::Interface => settings.ui_font_weight = weight,
            Self::Editor => settings.editor_font_weight = weight,
            Self::Terminal => settings.terminal_font_weight = weight,
        }
    }

    pub fn default_label(self) -> &'static str {
        match self {
            Self::Interface => tr!("settings.general.ui_font_family_system_default"),
            Self::Editor => tr!("settings.typography.editor_default_font"),
            Self::Terminal => tr!("settings.typography.terminal_default_font"),
        }
    }

    pub fn default_family(self, settings: &AppSettings) -> SharedString {
        match self {
            Self::Interface => ui::resolved_ui_font_family(&AppSettings::default()),
            Self::Editor => ui::resolved_editor_font_family(&AppSettings::default()),
            Self::Terminal => ui::resolved_editor_font_family(settings),
        }
    }

    pub fn choices(
        self,
        available: &[SharedString],
        configured: Option<&str>,
        query: &str,
    ) -> Vec<Option<SharedString>> {
        let query = query.trim().to_lowercase();
        let default_matches = self.default_label().to_lowercase().contains(&query);
        let mut choices = Vec::new();
        if default_matches {
            choices.push(None);
        }
        choices.extend(
            filter_available_fonts(available, configured, &query)
                .into_iter()
                .map(Some),
        );
        choices
    }

    pub fn selected_index(self, choices: &[Option<SharedString>], settings: &AppSettings) -> usize {
        let configured = self.family(settings).as_deref().map(str::to_lowercase);
        choices
            .iter()
            .position(|choice| choice.as_ref().map(|name| name.to_lowercase()) == configured)
            .unwrap_or(0)
    }
}

#[inline(never)]
pub(super) fn render_row(
    item: SettingItem,
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    match item {
        SettingItem::EditorFontFamily => render_font_family_row(FontTarget::Editor, wb, cx),
        SettingItem::TerminalFontFamily => render_font_family_row(FontTarget::Terminal, wb, cx),
        SettingItem::EditorFontWeight => render_font_weight_row(FontTarget::Editor, wb, cx),
        SettingItem::TerminalFontWeight => render_font_weight_row(FontTarget::Terminal, wb, cx),
        SettingItem::EditorLineHeight => render_line_height_row(wb, cx),
        SettingItem::EditorFontLigatures => render_font_toggle(
            item,
            "editor-ligatures",
            |settings| settings.editor_font_ligatures,
            |settings, value| settings.editor_font_ligatures = value,
            wb,
            cx,
        ),
        SettingItem::EditorItalicComments => render_font_toggle(
            item,
            "editor-italic-comments",
            |settings| settings.editor_italic_comments,
            |settings, value| settings.editor_italic_comments = value,
            wb,
            cx,
        ),
        SettingItem::TerminalFontLigatures => render_font_toggle(
            item,
            "terminal-ligatures",
            |settings| settings.terminal_font_ligatures,
            |settings, value| settings.terminal_font_ligatures = value,
            wb,
            cx,
        ),
        _ => unreachable!("non-typography setting passed to typography::render_row"),
    }
}

#[inline(never)]
pub(super) fn render_font_weight_row(
    target: FontTarget,
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let (item, row_id, reset_id, step_id) = match target {
        FontTarget::Interface => (
            SettingItem::UiFontWeight,
            "row-ui-font-weight",
            "reset-ui-font-weight",
            "step-ui-font-weight",
        ),
        FontTarget::Editor => (
            SettingItem::EditorFontWeight,
            "row-editor-font-weight",
            "reset-editor-font-weight",
            "step-editor-font-weight",
        ),
        FontTarget::Terminal => (
            SettingItem::TerminalFontWeight,
            "row-terminal-font-weight",
            "reset-terminal-font-weight",
            "step-terminal-font-weight",
        ),
    };
    let value = target.weight(&wb.settings_ui.config);
    let default = target.weight(&AppSettings::default());
    let reset = (value != default).then(|| {
        render_reset_link(reset_id, cx, move |this, window, cx| {
            this.update_app_settings(|settings| target.set_weight(settings, default), window, cx);
        })
    });
    let control = render_stepper(
        step_id,
        value.to_string(),
        value <= MIN_UI_FONT_WEIGHT,
        value >= MAX_UI_FONT_WEIGHT,
        move |this, window, cx| {
            this.update_app_settings(
                |settings| {
                    let value = target.weight(settings).saturating_sub(UI_FONT_WEIGHT_STEP);
                    target.set_weight(settings, value.max(MIN_UI_FONT_WEIGHT));
                },
                window,
                cx,
            );
        },
        move |this, window, cx| {
            this.update_app_settings(
                |settings| {
                    let value = target.weight(settings).saturating_add(UI_FONT_WEIGHT_STEP);
                    target.set_weight(settings, value.min(MAX_UI_FONT_WEIGHT));
                },
                window,
                cx,
            );
        },
        cx,
    );
    render_setting_row(row_id, item.label(), item.description(), reset, control, cx)
}

#[inline(never)]
fn render_line_height_row(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let item = SettingItem::EditorLineHeight;
    let value = wb.settings_ui.config.editor_line_height_percent;
    let default = AppSettings::default().editor_line_height_percent;
    let reset = (value != default).then(|| {
        render_reset_link("reset-editor-line-height", cx, move |this, window, cx| {
            this.update_app_settings(
                |settings| settings.editor_line_height_percent = default,
                window,
                cx,
            );
        })
    });
    let control = render_stepper(
        "step-editor-line-height",
        format!("{value}%"),
        value <= MIN_EDITOR_LINE_HEIGHT_PERCENT,
        value >= MAX_EDITOR_LINE_HEIGHT_PERCENT,
        |this, window, cx| {
            this.update_app_settings(
                |settings| {
                    settings.editor_line_height_percent = settings
                        .editor_line_height_percent
                        .saturating_sub(5)
                        .max(MIN_EDITOR_LINE_HEIGHT_PERCENT)
                },
                window,
                cx,
            );
        },
        |this, window, cx| {
            this.update_app_settings(
                |settings| {
                    settings.editor_line_height_percent = settings
                        .editor_line_height_percent
                        .saturating_add(5)
                        .min(MAX_EDITOR_LINE_HEIGHT_PERCENT)
                },
                window,
                cx,
            );
        },
        cx,
    );
    render_setting_row(
        "row-editor-line-height",
        item.label(),
        item.description(),
        reset,
        control,
        cx,
    )
}

#[inline(never)]
fn render_font_toggle(
    item: SettingItem,
    id: &'static str,
    value: fn(&AppSettings) -> bool,
    set_value: fn(&mut AppSettings, bool),
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let current = value(&wb.settings_ui.config);
    let default = value(&AppSettings::default());
    let reset = (current != default).then(|| {
        render_reset_link(id, cx, move |this, window, cx| {
            this.update_app_settings(|settings| set_value(settings, default), window, cx);
        })
    });
    let view = cx.entity();
    let control = Switch::new(SharedString::from(format!("switch-{id}")))
        .checked(current)
        .accessibility_label(item.label())
        .on_click(move |checked, window, cx| {
            view.update(cx, |this, cx| {
                this.update_app_settings(|settings| set_value(settings, *checked), window, cx);
            });
        })
        .into_any_element();
    render_setting_row(
        format!("row-{id}"),
        item.label(),
        item.description(),
        reset,
        control,
        cx,
    )
}

#[inline(never)]
pub(super) fn render_preview(wb: &PinaraWorkbench, cx: &App) -> AnyElement {
    let settings = &wb.settings_ui.config;
    let (font, font_size, line_height, sample, comment) = match wb.settings_ui.active_page {
        SettingsPage::Appearance => {
            let size =
                px(f32::from(settings.ui_font_size) * f32::from(settings.ui_zoom_percent) / 100.0);
            (
                configured_font(
                    ui::resolved_ui_font_family(settings),
                    settings.ui_font_weight,
                    true,
                ),
                size,
                size * 1.5,
                tr!("settings.typography.preview_interface"),
                None,
            )
        }
        SettingsPage::Terminal => {
            let typography = TerminalTypography::from_settings(settings);
            (
                typography.font,
                typography.font_size,
                typography.line_height,
                tr!("settings.typography.preview_terminal"),
                None,
            )
        }
        _ => {
            let typography = EditorTypography::from_settings(settings);
            let font_size = cx.theme().mono_font_size;
            (
                typography.font,
                font_size,
                font_size * typography.line_height,
                PREVIEW_CODE,
                Some(tr!("settings.typography.preview_comment")),
            )
        }
    };
    let comment_font = if settings.editor_italic_comments {
        font.clone().italic()
    } else {
        font.clone()
    };
    v_flex()
        .w_full()
        .gap(px(6.))
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(tr!("settings.typography.preview_title")),
        )
        .child(
            v_flex()
                .w_full()
                .p(px(12.))
                .rounded(px(ROW_RADIUS))
                .bg(cx.theme().background)
                .border_1()
                .border_color(cx.theme().border)
                .overflow_hidden()
                .font(font)
                .text_size(font_size)
                .line_height(line_height)
                .text_color(cx.theme().foreground)
                .when_some(comment, |body, text| {
                    body.child(
                        div()
                            .font(comment_font)
                            .text_color(cx.theme().muted_foreground)
                            .child(text),
                    )
                })
                .children(sample.lines().map(|line| div().child(line.to_owned()))),
        )
        .into_any_element()
}
