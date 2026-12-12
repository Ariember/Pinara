use super::super::query::{Location, Mode, Query, fuzzy_score};
use super::super::{Candidate, MAX_RESULTS, Target, ranked_matches};
use pinara_core::DocumentId;
use pinara_engine::process::CancelToken;

#[test]
fn prefixes_select_sources_without_interpreting_command_or_symbol_colons() {
    assert_eq!(Query::parse("  >  file: save ").mode, Mode::Commands);
    assert_eq!(Query::parse("  >  file: save ").text, "file: save");
    assert_eq!(Query::parse("@ std::vector").text, "std::vector");
    assert_eq!(Query::parse("# main.c").mode, Mode::Tabs);
    assert_eq!(Query::parse("% C++").mode, Mode::Languages);
    assert_eq!(Query::parse("% C++").text, "C++");
    assert_eq!(Query::parse("% language:12").location, None);
    assert_eq!(Query::parse(":12").mode, Mode::Line);
    assert_eq!(Query::parse("src/main.c").mode, Mode::Files);
}

#[test]
fn locations_preserve_drive_letters_unicode_and_one_based_columns() {
    for path in ["E:\\固件 工程\\main.c", "src/电机🙂.c", "/src/main.c"] {
        assert_eq!(
            Query::parse(&format!("{path}:42:8")),
            Query {
                mode: Mode::Files,
                text: path.to_string(),
                location: Some(Location {
                    line: 42,
                    column: Some(8)
                }),
                invalid_location: false,
            }
        );
        assert_eq!(
            Query::parse(&format!("{path}:42")).location,
            Some(Location {
                line: 42,
                column: None
            })
        );
    }
    assert_eq!(Query::parse("E:\\固件\\main.c").text, "E:\\固件\\main.c");
    assert!(!Query::parse("E:\\固件\\main.c").invalid_location);
    assert_eq!(
        Query::parse(":12:3").location,
        Some(Location {
            line: 12,
            column: Some(3)
        })
    );
    assert_eq!(Query::parse("# main.c:4").text, "main.c");
}

#[test]
fn malformed_locations_cannot_open_an_unintended_line() {
    for raw in [
        ":",
        ":0",
        ":-1",
        ":4294967296",
        ":1:0",
        "file.c:2:x",
        "file.c:2:",
        "file.c:2:3:4",
    ] {
        assert!(Query::parse(raw).invalid_location, "{raw}");
        assert!(Query::parse(raw).location.is_none(), "{raw}");
    }
}

#[test]
fn fuzzy_matching_preserves_unicode_and_prefers_complete_names() {
    let exact = fuzzy_score("main", "main", "src/main").unwrap();
    let prefix = fuzzy_score("main", "main_loop.c", "src/main_loop.c").unwrap();
    let scattered = fuzzy_score("main", "machine_interrupt.c", "src/machine_interrupt.c").unwrap();
    assert!(exact > prefix && prefix > scattered);
    assert!(fuzzy_score("机🙂", "电机_🙂_控制.c", "src/电机_🙂_控制.c").is_some());
    assert!(fuzzy_score("ÉTÉ", "été.c", "src/été.c").is_some());
    assert!(fuzzy_score("hal adc", "adc.c", "Drivers/HAL/adc.c").is_some());
    assert!(fuzzy_score("src\\adc", "adc.c", "src/adc.c").is_some());
    assert!(fuzzy_score("wrong", "adc.c", "Drivers/HAL/adc.c").is_none());
}

fn candidate(label: &str, path: &str, priority: usize) -> Candidate {
    Candidate {
        label: label.to_string(),
        detail: path.to_string(),
        search_path: path.to_string(),
        shortcut: None,
        badge: None,
        priority,
        target: Target::Tab(DocumentId(priority as u64)),
    }
}

#[test]
fn ranking_does_not_search_workspace_ancestors_unless_given_an_absolute_path() {
    let root = std::env::temp_dir().join("omega-workspace");
    let path = root.join("src/alpha.c");
    let absolute = path.to_string_lossy().into_owned();
    let mut file = candidate("alpha.c", &absolute, 0);
    file.detail = "src/alpha.c".into();
    let files = [file];
    assert!(
        ranked_matches("omega", &files, &CancelToken::new())
            .0
            .is_empty()
    );
    assert_eq!(
        ranked_matches("src/alpha", &files, &CancelToken::new()).0,
        vec![0]
    );
    assert_eq!(
        ranked_matches(&absolute, &files, &CancelToken::new()).0,
        vec![0]
    );
}

#[test]
fn ranking_prefers_open_tabs_only_after_match_quality_and_has_a_result_bound() {
    let candidates = vec![
        candidate("main.c", "src/main.c", usize::MAX),
        candidate("main.c", "tests/main.c", 0),
        candidate("machine.c", "src/machine.c", 1),
    ];
    assert_eq!(
        ranked_matches("main.c", &candidates, &CancelToken::new()).0,
        vec![1, 0, 2]
    );
    assert_eq!(
        ranked_matches("", &candidates, &CancelToken::new()).0,
        vec![1, 2, 0]
    );
    let candidates = (0..MAX_RESULTS + 25)
        .map(|i| candidate(&format!("file-{i}.c"), "src", i))
        .collect::<Vec<_>>();
    let (shown, total) = ranked_matches("file", &candidates, &CancelToken::new());
    assert_eq!(shown.len(), MAX_RESULTS);
    assert_eq!(total, MAX_RESULTS + 25);
    let cancel = CancelToken::new();
    cancel.cancel();
    assert_eq!(
        ranked_matches("file", &candidates, &cancel),
        (Vec::new(), 0)
    );
}
