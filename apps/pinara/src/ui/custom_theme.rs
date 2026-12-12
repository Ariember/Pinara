use gpui_kit::component::{
    ActiveTheme as _, ThemeConfig, ThemeMode, ThemeRegistry, highlighter::ThemeStyle,
};
use gpui_kit::{App, Hsla, SharedString, rgba};
use pinara_core::AppSettings;
use pinara_core::settings::custom_theme::{CustomTheme, CustomThemeAppearance};

pub fn customize(config: &mut ThemeConfig, settings: &AppSettings) {
    let mode = if config.mode == ThemeMode::Dark {
        CustomThemeAppearance::Dark
    } else {
        CustomThemeAppearance::Light
    };
    if let Some(theme) = settings.custom_themes.active(mode) {
        apply(config, theme, settings.editor_italic_comments);
    }
}

pub fn color(value: &str) -> Option<Hsla> {
    u32::from_str_radix(value.strip_prefix('#')?, 16)
        .ok()
        .map(|c| rgba(c).into())
}

pub fn preview_config(
    theme: &CustomTheme,
    settings: &AppSettings,
    dark: bool,
    cx: &App,
) -> ThemeConfig {
    let themes = ThemeRegistry::global(cx).themes();
    let name = if dark {
        super::DARK_THEME
    } else {
        super::LIGHT_THEME
    };
    let fallback = if dark {
        &cx.theme().dark_theme
    } else {
        &cx.theme().light_theme
    };
    let mut config = themes.get(name).unwrap_or(fallback).as_ref().clone();
    super::palette::customize(
        &mut config,
        if dark {
            settings.dark_scheme
        } else {
            settings.light_scheme
        },
        settings.editor_italic_comments,
    );
    apply(&mut config, theme, settings.editor_italic_comments);
    config
}

/// The same overlay is used for preview and the live workbench.
pub fn apply(config: &mut ThemeConfig, theme: &CustomTheme, italic_comments: bool) {
    let colors = &theme.colors;
    let c = &mut config.colors;
    macro_rules! set {
        ($key:literal, $($field:ident),+ $(,)?) => {
            if let Some(value) = colors.get($key) { $(c.$field = Some(SharedString::from(value.clone()));)+ }
        };
    }
    set!("editor.background", background, list, table, popover);
    set!("editor.foreground", foreground, popover_foreground);
    set!("editor.selectionBackground", selection);
    set!("editorCursor.foreground", caret);
    set!("sideBar.background", sidebar);
    set!("sideBar.foreground", sidebar_foreground);
    set!("panel.background", group_box);
    set!("panel.border", border, sidebar_border);
    set!("statusBar.background", status_bar);
    set!("titleBar.activeBackground", title_bar);
    set!("tab.activeBackground", tab_active);
    set!("tab.activeForeground", tab_active_foreground);
    set!("tab.inactiveBackground", tab_bar);
    set!("tab.inactiveForeground", tab_foreground);
    set!("focusBorder", ring);
    // A custom fill needs the theme's matching text and interaction colors.
    if colors.contains_key("button.background") {
        c.button_primary_foreground = c.primary_foreground.clone();
        c.button_primary_hover = c.primary_hover.clone();
        c.button_primary_active = c.primary_active.clone();
    }
    set!("button.background", primary, button_primary);
    set!(
        "button.foreground",
        primary_foreground,
        button_primary_foreground
    );
    set!(
        "button.hoverBackground",
        primary_hover,
        button_primary_hover
    );
    set!("input.border", input);
    set!("list.activeSelectionBackground", list_active);
    set!("list.activeSelectionForeground", list_highlight_foreground);
    set!("list.hoverBackground", list_hover);
    set!("textLink.foreground", link);
    let highlight = config.highlight.get_or_insert_default();
    for (key, field) in [
        ("editor.background", &mut highlight.editor_background),
        ("editor.foreground", &mut highlight.editor_foreground),
        (
            "editor.lineHighlightBackground",
            &mut highlight.editor_active_line,
        ),
        (
            "editorLineNumber.foreground",
            &mut highlight.editor_line_number,
        ),
        (
            "editorLineNumber.activeForeground",
            &mut highlight.editor_active_line_number,
        ),
        (
            "editorWhitespace.foreground",
            &mut highlight.editor_invisible,
        ),
    ] {
        if let Some(value) = colors.get(key).and_then(|value| color(value)) {
            *field = Some(value);
        }
    }
    let syntax = &mut highlight.syntax;
    for (key, field) in [
        ("comment", &mut syntax.comment),
        ("keyword", &mut syntax.keyword),
        ("string", &mut syntax.string),
        ("constant.numeric", &mut syntax.number),
        ("constant", &mut syntax.constant),
        ("entity.name.function", &mut syntax.function),
        ("entity.name.type", &mut syntax.type_),
        ("variable", &mut syntax.variable),
        ("support.function", &mut syntax.constructor),
        ("keyword.operator", &mut syntax.operator),
    ] {
        if let Some(value) = theme.tokens.get(key) {
            let style = serde_json::json!({ "color": value, "font_style": if key == "comment" && italic_comments { "italic" } else { "normal" } });
            if let Ok(style) = serde_json::from_value::<ThemeStyle>(style) {
                *field = Some(style);
            }
        }
    }
    if theme.tokens.contains_key("comment") {
        syntax.comment_doc = syntax.comment;
    }
}

#[cfg(test)]
#[path = "custom_theme/tests.rs"]
mod tests;
