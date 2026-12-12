use super::*;

#[test]
fn replacement_budget_is_shared_across_matches_and_documents() {
    for regular_expression in [false, true] {
        let pattern = TextSearchPattern::compile(
            "a",
            &TextSearchOptions {
                regular_expression,
                ..Default::default()
            },
        )
        .unwrap();
        let cancel = CancelToken::new();
        let mut remaining = 5;
        assert!(matches!(
            pattern.replacements_bounded("aa", "中", 2, &mut remaining, &cancel),
            Err(PinaraError::InvalidState(_))
        ));
        assert_eq!(remaining, 5);
        assert_eq!(
            pattern
                .replacements_bounded("a", "中", 2, &mut remaining, &cancel)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(remaining, 2);
        assert!(
            pattern
                .replacements_bounded("a", "中", 2, &mut remaining, &cancel)
                .is_err()
        );
        assert_eq!(remaining, 2);
        cancel.cancel();
        assert!(matches!(
            pattern.replacements_bounded("", "", 2, &mut remaining, &cancel),
            Err(PinaraError::Cancelled(_))
        ));
    }
}

#[test]
fn unicode_words_literals_and_capture_expansion() {
    let mut options = TextSearchOptions {
        whole_word: true,
        ..TextSearchOptions::default()
    };
    let pattern = TextSearchPattern::compile("é", &options).unwrap();
    assert_eq!(
        pattern.matches("É é_ é中 é").collect::<Vec<_>>(),
        vec![0..2, 13..15]
    );
    assert_eq!(pattern.replacements("é", "$0", 1).unwrap()[0].text, "$0");
    options.case_sensitive = true;
    assert_eq!(
        TextSearchPattern::compile("é", &options)
            .unwrap()
            .matches("É é")
            .collect::<Vec<_>>(),
        vec![3..5]
    );
    options.regular_expression = true;
    let pattern = TextSearchPattern::compile("(?P<name>pin)([0-9]+)", &options).unwrap();
    let edits = pattern.replacements("pin12 pin3", "${name}_$2", 2).unwrap();
    assert_eq!(
        edits[0],
        TextReplacement {
            range: 0..5,
            text: "pin_12".into()
        }
    );
    assert_eq!(edits[1].text, "pin_3");
    assert!(pattern.replacements("pin12 pin3", "x", 1).is_err());
}

#[test]
fn globs_invalid_patterns_and_empty_queries() {
    let options = TextSearchOptions {
        include_globs: vec!["**/*.{c,h}".into()],
        exclude_globs: vec!["**/generated/**".into()],
        ..TextSearchOptions::default()
    };
    let pattern = TextSearchPattern::compile("", &options).unwrap();
    assert!(pattern.accepts_path(Path::new("main.c")));
    assert!(pattern.accepts_path(Path::new("Core/Src/中文.c")));
    assert!(!pattern.accepts_path(Path::new("Core/generated/main.c")));
    assert!(!pattern.accepts_path(Path::new("main.rs")));
    assert!(!pattern.accepts_path(Path::new("target/main.c")));
    assert!(!pattern.accepts_path(Path::new(".cache/main.c")));
    assert_eq!(pattern.matches("anything").count(), 0);
    assert!(
        TextSearchPattern::compile(
            "[",
            &TextSearchOptions {
                regular_expression: true,
                ..TextSearchOptions::default()
            }
        )
        .is_err()
    );
    assert!(
        TextSearchPattern::compile(
            "x",
            &TextSearchOptions {
                include_globs: vec!["[".into()],
                ..TextSearchOptions::default()
            }
        )
        .is_err()
    );
}

#[test]
fn anchors_and_multiline_matches_preserve_character_boundaries() {
    let options = TextSearchOptions {
        regular_expression: true,
        ..TextSearchOptions::default()
    };
    let pattern = TextSearchPattern::compile("^", &options).unwrap();
    assert_eq!(
        pattern.matches("中\r\n😀").collect::<Vec<_>>(),
        vec![0..0, 5..5]
    );
    let pattern = TextSearchPattern::compile("中\\r?\\n😀", &options).unwrap();
    assert_eq!(pattern.matches("中\r\n😀").collect::<Vec<_>>(), vec![0..9]);
}
