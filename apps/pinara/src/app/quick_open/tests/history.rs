use super::super::history::{NavigationHistory, NavigationLocation};
use pinara_core::DocumentId;
use std::path::PathBuf;

fn location(document: u64, line: u32) -> NavigationLocation {
    NavigationLocation {
        document: DocumentId(document),
        path: Some(PathBuf::from(format!("file{document}.c"))),
        line,
        column: 4,
    }
}

#[test]
fn navigation_round_trip_preserves_exact_positions_and_deduplicates_sources() {
    let mut history = NavigationHistory::default();
    let a = location(1, 12);
    let b = location(2, 42);
    history.record(a.clone());
    history.record(a.clone());
    assert_eq!(history.lengths(), (1, 0));
    assert_eq!(
        history.step(false, Some(b.clone()), |_| true),
        Some(a.clone())
    );
    assert_eq!(
        history.step(true, Some(a.clone()), |_| true),
        Some(b.clone())
    );
    assert_eq!(history.step(false, Some(b), |_| true), Some(a));
}

#[test]
fn a_new_navigation_discards_forward_history_and_closed_untitled_entries_are_skipped() {
    let mut history = NavigationHistory::default();
    let a = location(1, 12);
    history.record(a.clone());
    history.record(NavigationLocation {
        path: None,
        ..location(2, 1)
    });
    assert_eq!(
        history.step(false, Some(location(3, 20)), |entry| entry.path.is_some()),
        Some(a.clone())
    );
    history.record(a);
    assert!(
        history
            .step(true, Some(location(4, 50)), |_| true)
            .is_none()
    );
}

#[test]
fn identical_current_locations_are_skipped_and_history_is_bounded() {
    let mut history = NavigationHistory::default();
    for line in 1..=250 {
        history.record(location(1, line));
    }
    assert_eq!(history.lengths(), (200, 0));
    assert_eq!(
        history.step(false, Some(location(1, 250)), |_| true),
        Some(location(1, 249))
    );
}

#[test]
fn reopened_document_identity_keeps_the_same_file_position() {
    let original = location(1, 7);
    let reopened = NavigationLocation {
        document: DocumentId(9),
        ..original.clone()
    };
    assert!(original.same_position(&reopened));
    assert!(!original.same_position(&NavigationLocation {
        column: 5,
        ..reopened
    }));
}
