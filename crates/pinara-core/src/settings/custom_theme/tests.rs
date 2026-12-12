use super::*;

fn sample() -> CustomTheme {
    parse_vscode_theme(r##"{"name":"My colors 色彩","colors":{"editor.background":"#faf"}}"##)
        .unwrap()
}

#[test]
fn custom_theme_edit_validates_all_colors_and_preserves_other_tokens() {
    let mut library = CustomThemeLibrary::default();
    let mut source = sample();
    source.tokens.insert("string".into(), "#010203ff".into());
    source
        .colors
        .insert("panel.border".into(), "#112233ff".into());
    let id = library.save_copy(source.clone()).unwrap();
    library
        .apply(Some(&id), CustomThemeAppearance::Dark)
        .unwrap();
    let original = library.themes[0].clone();
    let edited = original
        .with_basic_colors("  手工配色  ", "#A9F", "#BCDE", "#123456", "#FEDCBA98")
        .unwrap();
    assert_eq!(edited.name, "手工配色");
    assert_eq!(edited.colors["editor.background"], "#aa99ffff");
    assert_eq!(edited.colors["editor.foreground"], "#bbccddee");
    assert_eq!(edited.colors["button.background"], "#123456ff");
    assert_eq!(edited.colors["panel.border"], "#112233ff");
    assert_eq!(edited.tokens["comment"], "#fedcba98");
    assert_eq!(edited.tokens["string"], "#010203ff");
    for invalid in ["", "fff", "#1", "#12345", "#aaag", "#123 ", "#１２３"] {
        assert!(
            original
                .with_basic_colors("Valid", "#123", "#aaa", invalid, "#bbb")
                .is_err()
        );
    }
    assert!(
        original
            .with_basic_colors(" \t", "#123", "#aaa", "#bbb", "#ccc")
            .is_err()
    );
    for _ in 1..MAX_CUSTOM_THEMES {
        library.save_copy(source.clone()).unwrap();
    }
    assert_eq!(library.active(CustomThemeAppearance::Dark), Some(&original));
    library.replace(&original, edited.clone()).unwrap();
    assert_eq!(library.active(CustomThemeAppearance::Dark), Some(&edited));
    let saved = library.clone();
    assert!(library.replace(&original, edited.clone()).is_err());
    assert!(library.save_copy(edited).is_err());
    assert_eq!(library, saved);
}

#[test]
fn custom_theme_jsonc_preserves_strings_and_imports_only_allowlisted_colors() {
    let theme = parse_vscode_theme(
        r##"{
        // This text is deliberately independent of external themes.
        "name":"https://local/*color*/\"色彩", "type":"light",
        "colors": {"editor.foreground":"#AbC8", "unknown.field":"anything",},
        "tokenColors":[{"scope":["keyword", "unknown"],"settings":{"foreground":"#123456"}},],
    }"##,
    )
    .unwrap();
    assert_eq!(theme.name, "https://local/*color*/\"色彩");
    assert_eq!(theme.colors.len(), 1);
    assert_eq!(theme.colors["editor.foreground"], "#aabbcc88");
    assert_eq!(theme.tokens["keyword"], "#123456ff");
    assert_eq!(theme.appearance, CustomThemeAppearance::Light);
    assert_eq!(
        parse_vscode_theme("\u{feff}{/*多字节注释*/\"colors\":{\"editor.background\":\"#fff\"}}")
            .unwrap()
            .appearance,
        CustomThemeAppearance::Light
    );
}

#[test]
fn custom_theme_rejects_external_paths_bad_values_and_invalid_json() {
    for source in [
        r##"{"include":"../other.json","colors":{"editor.background":"#123"}}"##,
        r##"{"tokenColors":"./colors.json"}"##,
        r##"{"colors":{"editor.foreground":"red"}}"##,
        r##"{"colors":{"editor.foreground":null}}"##,
        r##"{"colors":{"editor.foreground":"#12345"}}"##,
        r##"{"name":"bad\nname","colors":{"editor.foreground":"#123"}}"##,
        r##"{"type":5,"colors":{"editor.foreground":"#123"}}"##,
        "[]",
        "{}",
        "{,}",
        "{\"colors\":{},,}",
        "{/*oops",
        "/*",
        "{\"colors\":{},}garbage",
    ] {
        assert!(parse_vscode_theme(source).is_err(), "accepted {source}");
    }
    assert!(parse_vscode_theme(&" ".repeat(MAX_THEME_BYTES + 1)).is_err());
    assert!(parse_vscode_theme(&format!("{}0{}", "[".repeat(140), "]".repeat(140))).is_err());
}

#[test]
fn custom_theme_library_separates_modes_copies_and_deletion() {
    let mut library = CustomThemeLibrary::default();
    let a = library.save_copy(sample()).unwrap();
    let b = library.save_copy(sample()).unwrap();
    assert_ne!(a, b);
    library
        .apply(Some(&a), CustomThemeAppearance::Light)
        .unwrap();
    library
        .apply(Some(&b), CustomThemeAppearance::Dark)
        .unwrap();
    assert_eq!(library.active(CustomThemeAppearance::Light).unwrap().id, a);
    let before = library.clone();
    assert!(
        library
            .apply(Some("missing"), CustomThemeAppearance::Light)
            .is_err()
    );
    assert_eq!(library, before);
    library.remove(&a);
    assert!(library.light.is_none());
    assert_eq!(library.dark.as_deref(), Some(b.as_str()));
    assert_eq!(library.themes.len(), 1);
    library.validate().unwrap();
    let roundtrip: CustomThemeLibrary =
        serde_json::from_str(&serde_json::to_string(&library).unwrap()).unwrap();
    assert_eq!(library, roundtrip);
}

#[test]
fn custom_theme_library_validates_persisted_data_and_capacity_without_mutation() {
    let mut library = CustomThemeLibrary::default();
    for _ in 0..MAX_CUSTOM_THEMES {
        library.save_copy(sample()).unwrap();
    }
    let before = library.clone();
    assert!(library.save_copy(sample()).is_err());
    assert_eq!(library, before);
    library.themes[0]
        .colors
        .insert("external.path".into(), "#123456ff".into());
    assert!(library.validate().is_err());
    library = before;
    library.light = Some("absent".into());
    assert!(library.validate().is_err());
    library.light = None;
    library.themes[1].id = library.themes[0].id.clone();
    assert!(library.validate().is_err());
}
