use super::*;
use gpui_kit::HighlightStyle;
use pinara_core::settings::custom_theme::parse_vscode_theme;

#[test]
fn custom_theme_overlay_changes_supported_colors_and_preserves_typography() {
    let theme = parse_vscode_theme(r##"{"colors":{"editor.background":"#123456","sideBar.background":"#234567","editor.selectionBackground":"#abcdef80"},"tokenColors":[{"scope":"comment","settings":{"foreground":"#654321"}}]}"##).unwrap();
    let mut config = ThemeConfig::default();
    config.font_family = Some("Existing UI Font".into());
    config.mono_font_size = Some(19.);
    let border = config.colors.border.clone();
    apply(&mut config, &theme, true);
    assert_eq!(config.colors.background.as_deref(), Some("#123456ff"));
    assert_eq!(config.colors.sidebar.as_deref(), Some("#234567ff"));
    assert_eq!(config.colors.selection.as_deref(), Some("#abcdef80"));
    assert_eq!(config.colors.border, border);
    assert_eq!(config.font_family.as_deref(), Some("Existing UI Font"));
    assert_eq!(config.mono_font_size, Some(19.));
    let highlight = config.highlight.unwrap();
    assert_eq!(highlight.editor_background, color("#123456ff"));
    let comment: HighlightStyle = highlight.syntax.comment.unwrap().into();
    assert_eq!(comment.color, color("#654321ff"));
    assert_eq!(comment.font_style, Some(gpui_kit::FontStyle::Italic));
}

#[test]
fn custom_theme_overlay_uses_only_the_requested_mode() {
    let mut settings = AppSettings::default();
    let theme = parse_vscode_theme(r##"{"colors":{"editor.background":"#123456"}}"##).unwrap();
    let id = settings.custom_themes.save_copy(theme).unwrap();
    settings
        .custom_themes
        .apply(Some(&id), CustomThemeAppearance::Dark)
        .unwrap();
    let mut light = ThemeConfig::default();
    light.mode = ThemeMode::Light;
    let before = light.colors.background.clone();
    customize(&mut light, &settings);
    assert_eq!(light.colors.background, before);
    light.mode = ThemeMode::Dark;
    customize(&mut light, &settings);
    assert_eq!(light.colors.background.as_deref(), Some("#123456ff"));
}
