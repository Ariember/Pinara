use std::ops::Range;

mod selection_limits;

use gpui_kit::base::input::{EditorState, FoldRange, RopeExt as _};
use gpui_kit::component::input::Editor;
use gpui_kit::{
    AppContext as _, Context, Entity, EntityInputHandler as _, IntoElement, ParentElement as _,
    Render, Styled as _, TestAppContext, VisualTestContext, Window, div,
};

use super::{EditCommand as Command, PinaraWorkbench, apply, history, markdown, selection, text};

fn selection(range: Range<usize>) -> text::Selections {
    vec![(range, false)]
}

fn selections(ranges: &[Range<usize>]) -> text::Selections {
    ranges.iter().cloned().map(|range| (range, false)).collect()
}

fn change(
    command: Command,
    source: &str,
    selected: text::Selections,
) -> (String, text::Selections) {
    let plan = text::plan(command, source, &selected, "c", 4).expect("valid command");
    let after = plan
        .selections
        .unwrap_or_else(|| text::map_selections(&selected, &plan.edits));
    let mut result = source.to_string();
    if let Some((range, replacement)) = text::combine_edits(source, &plan.edits) {
        result.replace_range(range, &replacement);
    }
    for (range, _) in &after {
        assert!(range.start <= range.end && range.end <= result.len());
        assert!(result.is_char_boundary(range.start) && result.is_char_boundary(range.end));
    }
    (result, after)
}

#[test]
fn line_movement_roundtrips_unicode_crlf_and_missing_final_newline() {
    for eol in ["\n", "\r\n"] {
        for trailing in [false, true] {
            let source =
                ["alpha", "中文", "😀beta", "omega"].join(eol) + if trailing { eol } else { "" };
            let rope = gpui_kit::base::input::Rope::from(source.as_str());
            for first in 1..4 {
                for end in first + 1..=4 {
                    let range = rope.line_start_offset(first)..if end < rope.lines_len() {
                        rope.line_start_offset(end)
                    } else {
                        source.len()
                    };
                    let before = vec![(range, true)];
                    let (moved, selected) = change(Command::MoveLinesUp, &source, before.clone());
                    let (restored, _) = change(Command::MoveLinesDown, &moved, selected);
                    assert_eq!(
                        restored, source,
                        "{first}..{end}, {eol:?}, trailing={trailing}"
                    );
                }
            }
        }
    }
}

#[test]
fn move_and_copy_lines_keep_carets_and_do_not_join_unterminated_lines() {
    let source = "first\n最后";
    let (moved, selected) = change(Command::MoveLinesUp, source, selection(6..6));
    assert_eq!(moved, "最后\nfirst");
    assert_eq!(selected, selection(0..0));
    let (copied, selected) = change(Command::CopyLinesDown, source, selection(6..6));
    assert_eq!(copied, "first\n最后\n最后");
    assert_eq!(selected, selection(13..13));
    let (copied, selected) = change(Command::CopyLinesUp, source, selection(6..6));
    assert_eq!(copied, "first\n最后\n最后");
    assert_eq!(selected, selection(6..6));
    assert_eq!(
        change(Command::MoveLinesUp, source, selection(0..0)).0,
        source
    );
    assert_eq!(
        change(Command::MoveLinesDown, source, selection(6..6)).0,
        source
    );
}

#[test]
fn disjoint_line_groups_move_together_and_overlapping_rows_edit_once() {
    let source = "a\nb\nc\nd\ne\nf";
    let (moved, selected) = change(Command::MoveLinesUp, source, selections(&[2..2, 8..8]));
    assert_eq!(moved, "b\na\nc\ne\nd\nf");
    assert_eq!(selected, selections(&[0..0, 6..6]));
    let (commented, _) = change(
        Command::ToggleLineComment,
        "int x;\n",
        selections(&[1..1, 5..5]),
    );
    assert_eq!(commented, "// int x;\n");
}

#[test]
fn deletion_handles_last_line_blank_document_and_exclusive_selection_end() {
    assert_eq!(
        change(Command::DeleteLine, "one\r\ntwo", selection(5..5)).0,
        "one"
    );
    assert_eq!(
        change(Command::DeleteLine, "one\ntwo\n", selection(8..8)).0,
        "one\ntwo"
    );
    assert_eq!(
        change(Command::DeleteLine, "one\ntwo\nthree", selection(0..4)).0,
        "two\nthree"
    );
    assert_eq!(change(Command::DeleteLine, "", selection(0..0)).0, "");
}

#[test]
fn inserted_lines_keep_indentation_and_an_atomic_crlf_sequence() {
    let (above, selected) = change(Command::InsertLineAbove, "\tvalue\r\nnext", selection(3..3));
    assert_eq!(above, "\t\r\n\tvalue\r\nnext");
    assert_eq!(selected, selection(1..1));
    let (below, selected) = change(Command::InsertLineBelow, "  value", selection(4..4));
    assert_eq!(below, "  value\n  ");
    assert_eq!(selected, selection(10..10));
    let (breaks, selected) = change(Command::InsertLineBreak, "a中b", selection(1..1));
    assert_eq!(breaks, "a\n中b");
    assert_eq!(selected, selection(1..1));
}

#[test]
fn joining_sorting_and_trimming_preserve_line_endings() {
    assert_eq!(
        change(
            Command::JoinLines,
            "  alpha  \r\n\tbeta\r\ngamma",
            selection(2..2)
        )
        .0,
        "  alpha beta\r\ngamma"
    );
    assert_eq!(
        change(Command::SortLinesAscending, "z\r\na\r\na", selection(0..0)).0,
        "a\r\na\r\nz"
    );
    assert_eq!(
        change(Command::SortLinesDescending, "z\na\nb\n", selection(2..6)).0,
        "z\nb\na\n"
    );
    assert_eq!(
        change(
            Command::TrimTrailingWhitespace,
            "中 \t\r\n\t😀  ",
            selection(0..0)
        )
        .0,
        "中\r\n\t😀"
    );
}

#[test]
fn comments_roundtrip_mixed_indent_without_commenting_excluded_line() {
    let source = "    alpha\r\n\tbeta\r\ngamma";
    let end = source.find("gamma").unwrap();
    let (commented, selected) = change(Command::ToggleLineComment, source, selection(0..end));
    assert_eq!(commented, " //    alpha\r\n\t// beta\r\ngamma");
    let restored = change(Command::ToggleLineComment, &commented, selected).0;
    assert_eq!(restored, source);
    let python = text::plan(
        Command::ToggleLineComment,
        "  value\n",
        &selection(0..0),
        "python",
        4,
    )
    .unwrap();
    assert_eq!(python.edits[0].replacement, "# ");
    assert_eq!(
        text::plan(
            Command::ToggleLineComment,
            "{}",
            &selection(0..0),
            "json",
            4
        )
        .unwrap_err(),
        text::EditError::Comment
    );
}

#[test]
fn block_comments_refuse_embedded_closers_and_leave_a_caret_inside_empty_comment() {
    let (commented, selected) = change(Command::ToggleBlockComment, "x", selection(0..1));
    assert_eq!(commented, "/* x */");
    assert_eq!(
        change(Command::ToggleBlockComment, &commented, selected).0,
        "x"
    );
    let (empty, selected) = change(Command::ToggleBlockComment, "", selection(0..0));
    assert_eq!(empty, "/*  */");
    assert_eq!(selected, selection(3..3));
    assert_eq!(change(Command::ToggleBlockComment, &empty, selected).0, "");
    assert_eq!(
        text::plan(
            Command::ToggleBlockComment,
            "x */ y",
            &selection(0..6),
            "c",
            4
        )
        .unwrap_err(),
        text::EditError::NestedComment
    );
}

#[test]
fn case_changes_support_expanding_unicode_and_word_at_end_of_document() {
    let source = "straße écho 😀";
    let (upper, selected) = change(
        Command::Uppercase,
        source,
        vec![(0..7, true), (8..13, false)],
    );
    assert_eq!(upper, "STRASSE ÉCHO 😀");
    assert_eq!(selected, vec![(0..7, true), (8..13, false)]);
    assert_eq!(
        change(Command::Uppercase, "straße", selection(7..7)).0,
        "STRASSE"
    );
    assert_eq!(
        change(Command::Titlecase, "rUST don't STOP", selection(0..15)).0,
        "Rust Don't Stop"
    );
}

#[test]
fn unicode_escape_roundtrip_and_invalid_sequences_are_all_or_nothing() {
    let source = "port 中 😀\n";
    let escaped = change(Command::EncodeUnicodeEscapes, source, selection(0..0)).0;
    assert_eq!(escaped, "port \\u4e2d \\ud83d\\ude00\n");
    assert_eq!(
        change(Command::DecodeUnicodeEscapes, &escaped, selection(0..0)).0,
        source
    );
    assert_eq!(
        change(
            Command::DecodeUnicodeEscapes,
            r"\u{1f680} \U00004e2d",
            selection(0..0)
        )
        .0,
        "🚀 中"
    );
    assert_eq!(
        change(Command::DecodeUnicodeEscapes, r"\\u4e2d", selection(0..0)).0,
        r"\\u4e2d"
    );
    for invalid in [
        r"\u12",
        r"\uxxxx",
        r"\ud800",
        r"\ud800\u0041",
        r"\udc00",
        r"\u{110000}",
        r"\Uffffffff",
    ] {
        assert_eq!(
            text::plan(
                Command::DecodeUnicodeEscapes,
                invalid,
                &selection(0..0),
                "c",
                4
            )
            .unwrap_err(),
            text::EditError::Unicode,
            "{invalid}"
        );
    }
    let source = r"\u0041 \u12";
    assert_eq!(
        text::plan(
            Command::DecodeUnicodeEscapes,
            source,
            &selections(&[0..6, 7..11]),
            "c",
            4
        )
        .unwrap_err(),
        text::EditError::Unicode
    );
}

#[test]
fn json_layout_preserves_duplicate_keys_number_spelling_and_string_whitespace() {
    let source = "{\"port\":1e+03,\"port\":123456789012345678901234567890,\"name\":\"A  中 \\\"B\",\"empty\":[]}\r\n";
    let formatted = change(Command::PrettyJson, source, selection(0..0)).0;
    assert!(formatted.starts_with("{\r\n  \"port\": 1e+03,"));
    assert!(formatted.contains("\"port\": 123456789012345678901234567890"));
    assert!(formatted.contains("\"name\": \"A  中 \\\"B\""));
    assert!(formatted.contains("\"empty\": []"));
    assert_eq!(
        change(Command::CompactJson, &formatted, selection(0..0)).0,
        source.trim_end()
    );
    for invalid in ["{", "[1,]", "{\"x\":NaN}", "true false"] {
        assert_eq!(
            text::plan(Command::PrettyJson, invalid, &selection(0..0), "json", 4).unwrap_err(),
            text::EditError::Json
        );
    }
}

#[test]
fn json_layout_preserves_nested_duplicate_keys_and_extreme_numeric_spellings() {
    let source = r#"{ "中": -0, "nested": { "a": 9007199254740993, "a": 0.123456789012345678901234567890 }, "list": [1E-300, 1e300, "\\\" ,:{}[]"] }"#;
    let compact = change(Command::CompactJson, source, selection(0..0)).0;
    assert!(compact.contains(r#""中":-0"#));
    assert!(compact.contains(r#""a":9007199254740993,"a":0.123456789012345678901234567890"#));
    assert!(compact.contains("[1E-300,1e300,"));
    let pretty = change(Command::PrettyJson, &compact, selection(0..0)).0;
    assert_eq!(
        change(Command::CompactJson, &pretty, selection(0..0)).0,
        compact
    );
    for invalid in ["1e400", "-01", "1.", "[true,]", r#"{"x":"\uD800"}"#] {
        let source = format!("{{\"ok\": 1}}\n{invalid}");
        for command in [Command::CompactJson, Command::PrettyJson] {
            assert_eq!(
                text::plan(
                    command,
                    &source,
                    &selections(&[0..9, 10..source.len()]),
                    "json",
                    4
                )
                .unwrap_err(),
                text::EditError::Json
            );
        }
    }
}

#[test]
fn indentation_conversion_uses_tab_stops_and_ignores_interior_tabs() {
    let source = " \tvalue\t= 1;\n      next";
    let spaces = change(Command::IndentationToSpaces, source, selection(0..0)).0;
    assert_eq!(spaces, "    value\t= 1;\n      next");
    assert_eq!(
        change(Command::IndentationToTabs, &spaces, selection(0..0)).0,
        "\tvalue\t= 1;\n\t  next"
    );
    assert_eq!(
        text::detect_indentation("root\n  one\n    two\n  three"),
        Some((2, true))
    );
    assert_eq!(text::detect_indentation("\tone\n\t\ttwo"), Some((4, false)));
    assert_eq!(text::detect_indentation("unindented\ncontent"), None);
}

#[test]
fn occurrence_selection_wraps_skips_selected_ranges_and_keeps_primary() {
    let source = "pin pinning pin 中 pin";
    let first =
        selection::occurrences(Command::SelectNextOccurrence, source, &selection(1..1)).unwrap();
    assert_eq!(first, selection(0..3));
    let next = selection::occurrences(Command::SelectNextOccurrence, source, &first).unwrap();
    assert_eq!(next, selections(&[4..7, 0..3]));
    let skipped = selection::occurrences(Command::SkipOccurrence, source, &next).unwrap();
    assert_eq!(skipped, selections(&[12..15, 0..3]));
    let all =
        selection::occurrences(Command::SelectAllOccurrences, source, &selection(1..1)).unwrap();
    assert_eq!(all, selections(&[0..3, 12..15, 20..23]));
    let wrapped =
        selection::occurrences(Command::SelectNextOccurrence, source, &selection(20..23)).unwrap();
    assert_eq!(wrapped, selections(&[0..3, 20..23]));
    assert_eq!(
        selection::occurrences(Command::SelectNextOccurrence, "   ", &selection(1..1)).unwrap(),
        selection(1..1)
    );
}

#[test]
fn bracket_pairs_ignore_comment_and_string_contents() {
    let source = "f(\"not )\", '\\'') { /* ] } */ a[0]; // }\n}";
    let pairs = selection::bracket_pairs(source);
    assert_eq!(pairs.len(), 3);
    assert!(
        pairs
            .iter()
            .any(|&(open, close)| &source[open..=close] == "[0]")
    );
    assert!(
        pairs
            .iter()
            .any(|&(open, close)| source.as_bytes()[open] == b'{' && close == source.len() - 1)
    );
    assert!(selection::bracket_pairs("([)]").is_empty());
}

#[test]
fn command_registry_has_unique_shortcuts_and_native_actions() {
    let mut keys = std::collections::HashSet::new();
    for &command in Command::ALL {
        assert!(!command.label().is_empty());
        if let Some(key) = command.key() {
            assert_eq!(key, key.to_lowercase());
            assert!(keys.insert(key), "duplicate shortcut {key}");
        }
    }
    assert_eq!(Command::SelectAllOccurrences.key(), Some("ctrl-shift-l"));
    assert_eq!(Command::CursorRedo.key(), Some("ctrl-alt-shift-u"));
    assert!(Command::Undo.native_action().is_some());
    assert!(Command::SelectNextOccurrence.native_action().is_none());
}

struct EditorFixture {
    state: Entity<EditorState>,
}

impl Render for EditorFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .child(Editor::new(&self.state).size_full())
    }
}

fn editor<'a>(
    cx: &'a mut TestAppContext,
    source: &str,
) -> (Entity<EditorState>, &'a mut VisualTestContext) {
    cx.background_executor.allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        super::init(cx);
    });
    let (view, vcx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx).language("c").folding(true);
            state.set_value(source.to_string(), window, cx);
            state
        });
        EditorFixture { state }
    });
    let state = view.read_with(vcx, |view, _| view.state.clone());
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        state.update(cx, |state, cx| state.focus(window, cx));
        window.draw(cx).clear(cx);
    });
    (state, vcx)
}

fn edit(
    command: Command,
    state: &Entity<EditorState>,
    vcx: &mut VisualTestContext,
    selected: text::Selections,
) {
    VisualTestContext::update(vcx, |window, cx| {
        state.update(cx, |state, cx| state.set_selections(selected.clone(), cx));
        history::track(state, cx);
        let source = state.read(cx).text().to_string();
        let plan = if markdown::is_command(command) {
            markdown::plan(command, &source, &selected)
        } else {
            text::plan(command, &source, &selected, "c", 4)
        }
        .unwrap();
        apply(state, plan, window, cx);
    });
    vcx.run_until_parked();
}

#[gpui_kit::test]
fn transformed_multiselections_undo_and_redo_in_one_step(cx: &mut TestAppContext) {
    let source = "écho and straße";
    let original = vec![(0..5, true), (10..17, false)];
    let (state, vcx) = editor(cx, source);
    edit(Command::Uppercase, &state, vcx, original.clone());
    assert_eq!(
        state.read_with(vcx, |state, _| state.text().to_string()),
        "ÉCHO and STRASSE"
    );
    let after = state.read_with(vcx, |state, _| state.selections());
    vcx.simulate_keystrokes("ctrl-z");
    vcx.run_until_parked();
    assert_eq!(
        state.read_with(vcx, |state, _| state.text().to_string()),
        source
    );
    assert_eq!(
        state.read_with(vcx, |state, _| state.selections()),
        original
    );
    vcx.simulate_keystrokes("ctrl-y");
    vcx.run_until_parked();
    assert_eq!(
        state.read_with(vcx, |state, _| state.text().to_string()),
        "ÉCHO and STRASSE"
    );
    assert_eq!(state.read_with(vcx, |state, _| state.selections()), after);
}

#[gpui_kit::test]
fn markdown_commands_restore_text_and_multiselections_with_one_undo(cx: &mut TestAppContext) {
    let source = "# 中文\t值\r\n第二行😀";
    let newline = source.find('\r').unwrap();
    let original = vec![(0..newline, true), (newline + 2..source.len(), false)];
    let (state, vcx) = editor(cx, source);
    for command in Command::ALL
        .iter()
        .copied()
        .filter(|command| markdown::is_command(*command))
    {
        VisualTestContext::update(vcx, |window, cx| {
            state.update(cx, |state, cx| state.set_value(source, window, cx));
        });
        vcx.run_until_parked();
        edit(command, &state, vcx, original.clone());
        let after_text = state.read_with(vcx, |state, _| state.text().to_string());
        let after_selection = state.read_with(vcx, |state, _| state.selections());
        assert_ne!(after_text, source, "{command:?}");
        vcx.simulate_keystrokes("ctrl-z");
        vcx.run_until_parked();
        assert_eq!(
            state.read_with(vcx, |state, _| state.text().to_string()),
            source,
            "{command:?}"
        );
        assert_eq!(
            state.read_with(vcx, |state, _| state.selections()),
            original,
            "{command:?}"
        );
        vcx.simulate_keystrokes("ctrl-y");
        vcx.run_until_parked();
        assert_eq!(
            state.read_with(vcx, |state, _| state.text().to_string()),
            after_text,
            "{command:?}"
        );
        assert_eq!(
            state.read_with(vcx, |state, _| state.selections()),
            after_selection,
            "{command:?}"
        );
    }
}

#[gpui_kit::test]
fn cursor_history_tracks_native_moves_and_invalidates_after_text_change(cx: &mut TestAppContext) {
    let (state, vcx) = editor(cx, "abc\nxyz");
    vcx.simulate_keystrokes("right right");
    let latest = state.read_with(vcx, |state, _| state.selections());
    VisualTestContext::update(vcx, |_, cx| {
        selection::run(Command::CursorUndo, &state, 4, cx).unwrap();
    });
    assert_ne!(state.read_with(vcx, |state, _| state.selections()), latest);
    VisualTestContext::update(vcx, |_, cx| {
        selection::run(Command::CursorRedo, &state, 4, cx).unwrap();
    });
    assert_eq!(state.read_with(vcx, |state, _| state.selections()), latest);
    vcx.simulate_keystrokes("q");
    vcx.run_until_parked();
    let after_edit = state.read_with(vcx, |state, _| state.selections());
    VisualTestContext::update(vcx, |_, cx| {
        selection::run(Command::CursorUndo, &state, 4, cx).unwrap();
    });
    assert_eq!(
        state.read_with(vcx, |state, _| state.selections()),
        after_edit
    );
}

#[gpui_kit::test]
fn expand_shrink_and_rectangular_selection_preserve_unicode_boundaries(cx: &mut TestAppContext) {
    let (state, vcx) = editor(cx, "  alpha(中);\n\t😀beta;\nx");
    VisualTestContext::update(vcx, |_, cx| {
        state.update(cx, |state, cx| state.set_selected_range(4..4, cx));
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |_, cx| {
        selection::run(Command::ExpandSelection, &state, 4, cx).unwrap();
    });
    assert_eq!(
        state.read_with(vcx, |state, _| state.selected_range()),
        2..7
    );
    VisualTestContext::update(vcx, |_, cx| {
        selection::run(Command::ShrinkSelection, &state, 4, cx).unwrap();
    });
    assert_eq!(
        state.read_with(vcx, |state, _| state.selected_range()),
        4..4
    );
    VisualTestContext::update(vcx, |_, cx| {
        selection::run(Command::ColumnSelectDown, &state, 4, cx).unwrap();
        selection::run(Command::ColumnSelectRight, &state, 4, cx).unwrap();
        selection::run(Command::ColumnSelectDown, &state, 4, cx).unwrap();
    });
    let text = state.read_with(vcx, |state, _| state.text().to_string());
    let selected = state.read_with(vcx, |state, _| state.selections());
    assert_eq!(selected.len(), 3);
    assert!(
        selected.iter().all(
            |(range, _)| text.is_char_boundary(range.start) && text.is_char_boundary(range.end)
        )
    );
    assert!(
        selected
            .iter()
            .any(|(range, _)| &text[range.clone()] == "😀")
    );
}

#[gpui_kit::test]
fn line_end_skips_cr_and_preserves_a_final_multibyte_character(cx: &mut TestAppContext) {
    let (state, vcx) = editor(cx, "中😀\r\n光");
    vcx.update(|_, cx| {
        for (start, end) in [(0, 7), (9, 12)] {
            state.update(cx, |state, cx| state.set_selected_range(start..start, cx));
            selection::run(Command::MoveToLineEnd, &state, 4, cx).unwrap();
            assert_eq!(state.read(cx).selected_range(), end..end);
        }
    });
}

#[gpui_kit::test]
fn transposition_uses_native_graphemes_for_emoji_and_combining_marks(cx: &mut TestAppContext) {
    let source = "a👩‍💻e\u{301}";
    let (state, vcx) = editor(cx, source);
    VisualTestContext::update(vcx, |window, cx| {
        let selected = selection(12..12);
        state.update(cx, |state, cx| state.set_selections(selected.clone(), cx));
        let plan = super::transpose(&state, source, &selected, window, cx).unwrap();
        apply(&state, plan, window, cx);
    });
    vcx.run_until_parked();
    assert_eq!(
        state.read_with(vcx, |state, _| state.text().to_string()),
        "ae\u{301}👩‍💻"
    );
    vcx.simulate_keystrokes("ctrl-z");
    vcx.run_until_parked();
    assert_eq!(
        state.read_with(vcx, |state, _| state.text().to_string()),
        source
    );
}

#[gpui_kit::test]
fn fold_commands_use_real_candidates_and_support_nested_levels(cx: &mut TestAppContext) {
    let (state, vcx) = editor(cx, "{\n  {\n    body\n  }\n}\n");
    VisualTestContext::update(vcx, |_, cx| {
        state.update(cx, |state, cx| {
            state.apply_highlighter_fold_candidates(
                vec![FoldRange::new(0, 4), FoldRange::new(1, 3)],
                cx,
            );
            state.set_selected_range(0..0, cx);
        });
        Command::FoldRecursively.run_folding(&state, cx);
    });
    assert_eq!(
        state.read_with(vcx, |state, _| state.display_map().folded_ranges().len()),
        2
    );
    VisualTestContext::update(vcx, |_, cx| {
        Command::UnfoldAll.run_folding(&state, cx);
        Command::FoldLevel2.run_folding(&state, cx);
    });
    assert_eq!(
        state.read_with(vcx, |state, _| state.display_map().folded_ranges().to_vec()),
        vec![FoldRange::new(1, 3)]
    );
}

#[gpui_kit::test]
fn workbench_commands_respect_manual_disk_readonly_and_ime(cx: &mut TestAppContext) {
    use crate::workbench::WorkbenchConfig;
    use pinara_engine::EngineRuntime;
    cx.background_executor.allow_parking();
    let dir = super::super::tests::unique_test_dir("edit-commands-protection");
    std::fs::write(
        dir.join("settings.toml"),
        "show_bottom_panel_on_startup = false\n",
    )
    .unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        super::init(cx);
    });
    let (workbench, vcx) = cx.add_window_view(|window, cx| {
        let mut wb = PinaraWorkbench::new_with_config(
            EngineRuntime::new().unwrap(),
            None,
            None,
            WorkbenchConfig {
                config_dir: Some(dir.clone()),
                artifact_cache_dir: Some(dir.join("artifacts")),
                auto_probe_tools_on_startup: false,
                ..WorkbenchConfig::default()
            },
            window,
            cx,
        );
        wb.new_untitled_tab(window, cx);
        wb
    });
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            let tab = wb.active_tab_mut().unwrap();
            let state = tab.editor.entity().clone();
            state.update(cx, |state, cx| {
                state.set_value("alpha", window, cx);
                state.set_selected_range(0..5, cx);
            });
            tab.editor.set_manual_readonly(true, cx);
            Command::Uppercase.run(wb, window, cx);
            assert_eq!(state.read(cx).text().to_string(), "alpha");
            wb.active_tab_mut()
                .unwrap()
                .editor
                .set_manual_readonly(false, cx);
            wb.active_tab_mut().unwrap().meta.disk_metadata.read_only = true;
            Command::DeleteLine.run(wb, window, cx);
            assert_eq!(state.read(cx).text().to_string(), "alpha");
            wb.active_tab_mut().unwrap().meta.disk_metadata.read_only = false;
            state.update(cx, |state, cx| {
                state.set_readonly(false, cx);
                state.set_selected_range(5..5, cx);
                state.replace_and_mark_text_in_range(None, "zhong", None, window, cx);
            });
            let composing = state.read(cx).text().to_string();
            Command::Uppercase.run(wb, window, cx);
            assert!(state.read(cx).is_composing());
            assert_eq!(state.read(cx).text().to_string(), composing);
            state.update(cx, |state, cx| {
                state.replace_text_in_range(None, "中", window, cx)
            });
            assert_eq!(state.read(cx).text().to_string(), "alpha中");
            let commands: Vec<_> = Command::ALL
                .iter()
                .copied()
                .filter(|command| markdown::is_command(*command))
                .collect();
            for command in &commands {
                command.run(wb, window, cx);
                assert_eq!(
                    state.read(cx).text().to_string(),
                    "alpha中",
                    "language guard for {command:?}"
                );
                assert_eq!(
                    wb.status_notice,
                    pinara_core::tr!("editor.commands.markdown_only")
                );
            }
            wb.active_tab_mut()
                .unwrap()
                .editor
                .set_language_by_id("markdown", cx);
            for protection in 0..3 {
                match protection {
                    0 => wb
                        .active_tab_mut()
                        .unwrap()
                        .editor
                        .set_manual_readonly(true, cx),
                    1 => wb.active_tab_mut().unwrap().meta.disk_metadata.read_only = true,
                    _ => state.update(cx, |state, cx| state.set_readonly(true, cx)),
                }
                for command in &commands {
                    command.run(wb, window, cx);
                    assert_eq!(
                        state.read(cx).text().to_string(),
                        "alpha中",
                        "readonly guard for {command:?}"
                    );
                    assert_eq!(
                        wb.status_notice,
                        pinara_core::tr!("editor.commands.readonly")
                    );
                }
                wb.active_tab_mut()
                    .unwrap()
                    .editor
                    .set_manual_readonly(false, cx);
                wb.active_tab_mut().unwrap().meta.disk_metadata.read_only = false;
                state.update(cx, |state, cx| state.set_readonly(false, cx));
            }
            state.update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "wen", None, window, cx)
            });
            let composing = state.read(cx).text().to_string();
            for command in commands.iter().chain(
                [
                    Command::SelectAllOccurrences,
                    Command::CursorsAtLineEnds,
                    Command::ColumnSelectRight,
                ]
                .iter(),
            ) {
                command.run(wb, window, cx);
                assert!(state.read(cx).is_composing());
                assert_eq!(
                    state.read(cx).text().to_string(),
                    composing,
                    "IME guard for {command:?}"
                );
                assert_eq!(
                    wb.status_notice,
                    pinara_core::tr!("editor.commands.composing")
                );
            }
            state.update(cx, |state, cx| {
                state.replace_text_in_range(None, "文", window, cx);
                state.set_selected_range(5..11, cx);
            });
            Command::MarkdownBold.run(wb, window, cx);
            assert_eq!(state.read(cx).text().to_string(), "alpha**中文**");
            let source = "a\n".repeat(super::MAX_SELECTIONS + 1);
            state.update(cx, |state, cx| state.set_value(source.clone(), window, cx));
            wb.active_tab_mut()
                .unwrap()
                .editor
                .set_manual_readonly(true, cx);
            for (command, range) in [
                (Command::SelectAllOccurrences, 0..1),
                (Command::CursorsAtLineEnds, 0..source.len()),
                (Command::ColumnSelectRight, 0..source.len()),
            ] {
                history::select(&state, selection(range.clone()), cx);
                command.run(wb, window, cx);
                assert_eq!(state.read(cx).selections(), selection(range));
                assert_eq!(state.read(cx).text().to_string(), source);
                assert!(wb.active_tab().unwrap().is_readonly());
                assert_eq!(
                    wb.status_notice,
                    pinara_core::tr!(
                        "editor.commands.selection_limit",
                        limit = super::MAX_SELECTIONS
                    )
                );
            }
            wb.finalize_window_close(window, cx);
        });
    });
    drop(workbench);
    vcx.run_until_parked();
    std::fs::remove_dir_all(dir).unwrap();
}
