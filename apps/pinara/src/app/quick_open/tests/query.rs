use super::super::query::{FuzzyQuery, Location, Mode, Query};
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

fn fuzzy_score(query: &str, name: &str, path: &str) -> Option<i64> {
    FuzzyQuery::new(query).score(name, path)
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

#[test]
fn fuzzy_query_preserves_unicode_whitespace_and_scores_when_reused() {
    let mut query = FuzzyQuery::new("\tÉTÉ\u{2003}机🙂\n");
    assert_eq!(query.score("été", "机🙂"), Some(21_000));
    assert_eq!(query.score("été", "missing"), None);
    assert_eq!(query.score("机🙂", "été"), Some(21_000));
    assert_eq!(fuzzy_score("İ", "i\u{307}", ""), Some(11_000));
    assert_eq!(fuzzy_score("été été", "été", ""), Some(22_000));
    for query in ["", " \t\r\n\u{a0}\u{2003}"] {
        assert_eq!(fuzzy_score(query, "", ""), Some(0));
        assert_eq!(fuzzy_score(query, "été", "机🙂"), Some(0));
    }
}

#[test]
fn ranking_preserves_ties_and_totals_at_the_result_bound() {
    for count in [
        0,
        1,
        MAX_RESULTS - 1,
        MAX_RESULTS,
        MAX_RESULTS + 1,
        MAX_RESULTS + 25,
    ] {
        let candidates = vec![candidate("main.c", "src/main.c", 0); count];
        for query in ["", "main"] {
            let (shown, total) = ranked_matches(query, &candidates, &CancelToken::new());
            assert_eq!(total, count);
            assert_eq!(shown, (0..count.min(MAX_RESULTS)).collect::<Vec<_>>());
        }
        assert_eq!(
            ranked_matches("missing", &candidates, &CancelToken::new()),
            (Vec::new(), 0)
        );
    }
}

#[test]
fn ranking_preserves_all_ordering_fields_when_truncated() {
    let repeats = MAX_RESULTS / 5 + 5;
    let candidates = (0..repeats)
        .flat_map(|_| {
            [
                candidate("main", "b", 1),
                candidate("main", "a", 1),
                candidate("more", "a", 0),
                candidate("many", "a", 1),
                candidate("m", "z", 9),
                candidate("other", "z", 0),
            ]
        })
        .collect::<Vec<_>>();
    let expected = [4, 2, 1, 0, 3]
        .into_iter()
        .flat_map(|group| (0..repeats).map(move |repeat| repeat * 6 + group))
        .take(MAX_RESULTS)
        .collect::<Vec<_>>();
    let (shown, total) = ranked_matches("m", &candidates, &CancelToken::new());
    assert_eq!(total, repeats * 5);
    assert_eq!(shown, expected);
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
