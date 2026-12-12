use super::*;
use crate::app::edit_commands::MAX_SELECTIONS;
use gpui_kit::base::input::Rope;

#[test]
fn all_occurrences_accepts_limit_and_rejects_large_input() {
    let source = "a".repeat(MAX_SELECTIONS);
    let current = selection(7..8);
    let all = selection::occurrences(Command::SelectAllOccurrences, &source, &current).unwrap();
    assert_eq!(all.len(), MAX_SELECTIONS);
    assert_eq!(all[0], (7..8, false));
    assert_eq!(all[1], (0..1, false));
    assert_eq!(
        all.last(),
        Some(&(MAX_SELECTIONS - 1..MAX_SELECTIONS, false))
    );
    for count in [MAX_SELECTIONS + 1, 2 * 1024 * 1024] {
        let source = "a".repeat(count);
        assert_eq!(
            selection::occurrences(Command::SelectAllOccurrences, &source, &current),
            Err(selection::SelectionLimit)
        );
        assert_eq!(
            selection::occurrences(Command::SelectNextOccurrence, &source, &current).unwrap(),
            selections(&[8..9, 7..8])
        );
        assert_eq!(
            selection::occurrences(Command::SkipOccurrence, &source, &current).unwrap(),
            selection(8..9)
        );
        assert_eq!(
            selection::occurrences(
                Command::SelectNextOccurrence,
                &source,
                &selection(count - 1..count),
            )
            .unwrap(),
            selections(&[0..1, count - 1..count])
        );
    }
}

#[test]
fn occurrence_iteration_preserves_global_nonoverlap_and_unicode() {
    // Starting a fresh search at the cursor would change non-overlapping match alignment.
    assert_eq!(
        selection::occurrences(Command::SelectNextOccurrence, "aaaaaa", &selection(1..3)).unwrap(),
        selections(&[4..6, 1..3])
    );
    assert_eq!(
        selection::occurrences(Command::SkipOccurrence, "aaaaaa", &selection(4..6)).unwrap(),
        selection(0..2)
    );
    assert_eq!(
        selection::occurrences(
            Command::SelectAllOccurrences,
            "中 中文 中",
            &selection(0..0),
        )
        .unwrap(),
        selections(&[0..3, 11..14])
    );
    let all = selections(&[4..7, 0..3]);
    for command in [Command::SelectNextOccurrence, Command::SkipOccurrence] {
        assert_eq!(selection::occurrences(command, "中 中", &all).unwrap(), all);
    }
}

#[test]
fn line_end_cursors_are_bounded_and_keep_primary_with_shared_rows() {
    let source = "中\r\n".repeat(MAX_SELECTIONS + 1);
    let rope = Rope::from(source.as_str());
    let all = selection::line_end_cursors(&rope, &selection(0..MAX_SELECTIONS * 5)).unwrap();
    assert_eq!(all.len(), MAX_SELECTIONS);
    assert_eq!(all[0], (3..3, false));
    assert_eq!(
        all.last(),
        Some(&(MAX_SELECTIONS * 5 - 2..MAX_SELECTIONS * 5 - 2, false))
    );
    assert_eq!(
        selection::line_end_cursors(&rope, &selection(0..source.len())),
        Err(selection::SelectionLimit)
    );
    assert_eq!(
        selection::line_end_cursors(
            &rope,
            &selections(&[
                0..MAX_SELECTIONS / 2 * 5 - 2,
                MAX_SELECTIONS / 2 * 5..source.len()
            ]),
        ),
        Err(selection::SelectionLimit)
    );
    assert_eq!(
        selection::line_end_cursors(&rope, &selections(&[0..MAX_SELECTIONS * 5, 3..3])).unwrap(),
        all
    );
    assert_eq!(
        selection::line_end_cursors(&Rope::from("abc\r\n中"), &selections(&[5..5, 0..1, 2..3]))
            .unwrap(),
        selections(&[8..8, 3..3])
    );
}

#[gpui_kit::test]
fn rejected_bulk_selection_keeps_text_and_cursor_redo(cx: &mut TestAppContext) {
    let original = "a\n".repeat(MAX_SELECTIONS + 1);
    let (state, vcx) = editor(cx, &original);
    vcx.update(|window, cx| {
        state.update(cx, |state, cx| {
            state.set_selected_range(0..0, cx);
            state.replace("x", window, cx);
        });
    });
    vcx.run_until_parked();
    let source = format!("x{original}");
    vcx.update(|_, cx| {
        for (command, current) in [
            (Command::SelectAllOccurrences, selection(1..2)),
            (Command::CursorsAtLineEnds, selection(0..source.len())),
            (Command::ColumnSelectRight, selection(0..source.len())),
        ] {
            history::select(&state, current.clone(), cx);
            let later = selection(2..3);
            history::select(&state, later.clone(), cx);
            history::cursor_step(&state, true, cx);
            assert_eq!(state.read(cx).selections(), current);
            assert_eq!(
                selection::run(command, &state, 4, cx),
                Err(selection::SelectionLimit)
            );
            assert_eq!(state.read(cx).selections(), current);
            assert_eq!(state.read(cx).text().to_string(), source);
            history::cursor_step(&state, false, cx);
            assert_eq!(state.read(cx).selections(), later);
            history::cursor_step(&state, true, cx);
            assert_eq!(state.read(cx).selections(), current);
        }
    });
    vcx.simulate_keystrokes("ctrl-z");
    vcx.run_until_parked();
    assert_eq!(
        state.read_with(vcx, |state, _| state.text().to_string()),
        original
    );
    vcx.simulate_keystrokes("ctrl-y");
    vcx.run_until_parked();
    assert_eq!(
        state.read_with(vcx, |state, _| state.text().to_string()),
        source
    );
}

#[gpui_kit::test]
fn rectangle_limit_rejection_preserves_anchor_and_direction(cx: &mut TestAppContext) {
    let source = "a\n".repeat(MAX_SELECTIONS + 1);
    let (state, vcx) = editor(cx, &source);
    vcx.update(|_, cx| {
        history::select(&state, selection(0..(MAX_SELECTIONS - 1) * 2), cx);
        selection::run(Command::ColumnSelectRight, &state, 4, cx).unwrap();
        let at_limit = state.read(cx).selections();
        assert_eq!(at_limit.len(), MAX_SELECTIONS);
        assert_eq!(
            at_limit[0],
            (
                (MAX_SELECTIONS - 1) * 2..(MAX_SELECTIONS - 1) * 2 + 1,
                false
            )
        );
        assert_eq!(
            selection::run(Command::ColumnSelectDown, &state, 4, cx),
            Err(selection::SelectionLimit)
        );
        assert_eq!(state.read(cx).selections(), at_limit);
        selection::run(Command::ColumnSelectUp, &state, 4, cx).unwrap();
        assert_eq!(state.read(cx).selections().len(), MAX_SELECTIONS - 1);
        history::cursor_step(&state, true, cx);
        assert_eq!(state.read(cx).selections(), at_limit);
        assert_eq!(state.read(cx).text().to_string(), source);
    });
}
