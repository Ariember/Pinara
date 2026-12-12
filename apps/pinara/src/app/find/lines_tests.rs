use gpui_kit::base::input::Rope;

use super::lines::*;
use super::tests::{finish, mount};
use gpui_kit::{EntityInputHandler as _, TestAppContext, VisualTestContext};

#[test]
fn matching_lines_deduplicate_and_keep_original_unicode_offsets() {
    let source = Rope::from("灯 pin pin\r\nplain\r\npin 🚀\n");
    let matches = vec![4..7, 8..11, 20..23];
    let mut lines = MatchingLines {
        open: true,
        ..Default::default()
    };
    lines.refresh(&source, &matches);
    assert_eq!(
        lines
            .rows
            .iter()
            .map(|row| (row.line, row.first_match))
            .collect::<Vec<_>>(),
        vec![(0, 0), (2, 2)]
    );
    assert_eq!(
        lines.rows[0].preview(&source, &matches),
        ("灯 pin pin".into(), vec![4..7, 8..11])
    );
    assert_eq!(
        lines.rows[1].preview(&source, &matches),
        ("pin 🚀".into(), std::iter::once(0..3).collect())
    );
    lines.open = false;
    lines.refresh(&source, &matches);
    assert!(lines.rows.is_empty());
}

#[test]
fn multiline_and_empty_matches_keep_all_touched_lines_with_bounded_previews() {
    let source = Rope::from("one\r\ntwo\nend\n");
    let matches = vec![1..7, 9..9, 13..13];
    let mut lines = MatchingLines {
        open: true,
        ..Default::default()
    };
    lines.refresh(&source, &matches);
    assert_eq!(
        lines.rows.iter().map(|row| row.line).collect::<Vec<_>>(),
        vec![0, 1, 2, 3]
    );
    let long = Rope::from(format!("{}灯", "x".repeat(100_000)));
    let matches = std::iter::once(100_000..100_003).collect::<Vec<_>>();
    lines.refresh(&long, &matches);
    let (preview, highlights) = lines.rows[0].preview(&long, &matches);
    assert!(preview.len() <= 1024);
    assert_eq!(&preview[highlights[0].clone()], "灯");
    let source = Rope::from("x\n".repeat(MAX_LINES + 1));
    let matches = (0..MAX_LINES + 1)
        .map(|index| index * 2..index * 2 + 1)
        .collect::<Vec<_>>();
    lines.refresh(&source, &matches);
    assert_eq!(lines.rows.len(), MAX_LINES);
    assert!(lines.truncated);
}

#[gpui_kit::test]
fn matching_line_navigation_keeps_readonly_text_and_ime_selection_intact(cx: &mut TestAppContext) {
    let initial = "pin pin\r\nplain\r\n灯 pin";
    let (workbench, vcx, directory) = mount(initial, cx);
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            let editor = wb.active_tab().unwrap().editor.entity().clone();
            editor.update(cx, |state, cx| state.set_readonly(true, cx));
            wb.open_editor_find_bar(false, window, cx);
            wb.editor_bars.find_input.update(cx, |input, cx| {
                input.set_value("pin".to_string(), window, cx)
            });
            wb.sync_editor_find_query(cx);
            wb.toggle_matching_lines(window, cx);
            assert_eq!(wb.editor_bars.search.lines.rows.len(), 2);
            wb.select_matching_line(1, window, cx);
            assert_eq!(editor.read(cx).selected_range(), 20..23);
            assert_eq!(editor.read(cx).text().to_string(), initial);
            wb.toggle_matching_lines(window, cx);
            assert!(wb.editor_bars.search.lines.rows.is_empty());
            assert_eq!(editor.read(cx).selected_range(), 20..23);
            wb.toggle_matching_lines(window, cx);
            wb.editor_bars.find_input.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "拼", None, window, cx)
            });
            wb.select_matching_line(0, window, cx);
            wb.toggle_matching_lines(window, cx);
            assert_eq!(editor.read(cx).selected_range(), 20..23);
            assert!(wb.editor_bars.search.lines.open);
        });
        window.draw(cx).clear(cx);
    });
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn matching_lines_preserve_folds_and_navigate_multiline_match_to_clicked_line(
    cx: &mut TestAppContext,
) {
    let (workbench, vcx, directory) = mount("{\n alpha\n beta\n}\n", cx);
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            let editor = wb.active_tab().unwrap().editor.entity().clone();
            editor.update(cx, |state, cx| {
                state.apply_highlighter_fold_candidates(
                    vec![gpui_kit::base::input::FoldRange::new(0, 3)],
                    cx,
                );
                assert!(state.set_folded(0, true, cx));
            });
            wb.open_editor_find_bar(false, window, cx);
            wb.editor_bars.search.regular_expression = true;
            wb.editor_bars.find_input.update(cx, |input, cx| {
                input.set_value("alpha\\n beta".to_string(), window, cx)
            });
            wb.sync_editor_find_query(cx);
            wb.toggle_matching_lines(window, cx);
            assert_eq!(wb.editor_bars.search.lines.rows.len(), 2);
            wb.select_matching_line(1, window, cx);
            assert_eq!(editor.read(cx).selected_range(), 9..14);
            assert_eq!(editor.read(cx).display_map().folded_ranges().len(), 1);
            assert_eq!(editor.read(cx).text().to_string(), "{\n alpha\n beta\n}\n");
            wb.toggle_matching_lines(window, cx);
            assert_eq!(editor.read(cx).display_map().folded_ranges().len(), 1);
        });
        window.draw(cx).clear(cx);
    });
    finish(workbench, vcx, directory);
}
