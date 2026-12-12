use super::*;
use crate::app::find::tests::{finish, mount};
use gpui_kit::{EntityInputHandler as _, TestAppContext, VisualTestContext};

#[test]
fn selected_text_and_unicode_word_are_literal_and_bounded() {
    let source = Rope::from("a.b e\u{301}_灯 🚀 last");
    assert_eq!(selected_keyword(&source, 0..3), Ok(Some("a.b".into())));
    assert_eq!(
        selected_keyword(&source, 8..8),
        Ok(Some("e\u{301}_灯".into()))
    );
    assert_eq!(selected_keyword(&source, 12..12), Ok(None));
    assert_eq!(
        selected_keyword(&source, source.len()..source.len()),
        Ok(Some("last".into()))
    );
    let long = Rope::from("x".repeat(MAX_KEYWORD_BYTES + 10));
    assert_eq!(selected_keyword(&long, 0..long.len()), Err(()));
    assert_eq!(selected_keyword(&long, 3000..3000), Err(()));
}

#[test]
fn keyword_scan_handles_literals_cancellation_and_result_limit() {
    let cancel = CancelToken::new();
    assert_eq!(
        keyword_matches(&Rope::from("灯. 灯x 灯."), "灯.", &cancel).unwrap(),
        (vec![0..4, 10..14], false)
    );
    let (ranges, truncated) =
        keyword_matches(&Rope::from("a".repeat(MAX_MATCHES + 1)), "a", &cancel).unwrap();
    assert_eq!(ranges.len(), MAX_MATCHES);
    assert!(truncated);
    cancel.cancel();
    assert!(keyword_matches(&Rope::from("a"), "a", &cancel).is_err());
}

#[gpui_kit::test]
fn persistent_highlight_yields_to_find_tracks_edits_and_preserves_other_decorations(
    cx: &mut TestAppContext,
) {
    let (workbench, vcx, directory) = mount("灯 pin pin", cx);
    let editor = workbench.read_with(vcx, |wb, _| {
        wb.active_tab().unwrap().editor.entity().clone()
    });
    let other = editor.update(vcx, |state, cx| {
        state.set_selected_range(4..7, cx);
        state.create_range_decorations_collection(vec![RangeDecoration::new(0..3)], cx)
    });
    workbench.update(vcx, |wb, cx| wb.toggle_keyword_highlight(cx));
    vcx.run_until_parked();
    workbench.read_with(vcx, |wb, cx| {
        assert!(!wb.editor_bars.find_open);
        assert_eq!(
            wb.editor_bars
                .keyword
                .decorations
                .as_ref()
                .unwrap()
                .get_ranges(cx),
            vec![4..7, 8..11]
        );
        assert_eq!(editor.read(cx).selected_range(), 4..7);
        assert_eq!(
            other.get_ranges(cx),
            std::iter::once(0..3).collect::<Vec<_>>()
        );
    });
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_editor_find_bar(false, window, cx);
            assert!(wb.editor_bars.keyword.decorations.is_none());
            wb.close_editor_bars(window, cx);
        })
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            assert!(wb.editor_bars.keyword.decorations.is_some());
            editor.update(cx, |state, cx| state.set_selected_range(4..7, cx));
            wb.active_tab()
                .unwrap()
                .editor
                .replace_selected_text("new".into(), window, cx);
        })
    });
    vcx.run_until_parked();
    workbench.read_with(vcx, |wb, cx| {
        assert_eq!(
            wb.editor_bars
                .keyword
                .decorations
                .as_ref()
                .unwrap()
                .get_ranges(cx),
            std::iter::once(8..11).collect::<Vec<_>>()
        );
        assert_eq!(editor.read(cx).text().to_string(), "灯 new pin");
    });
    VisualTestContext::update(vcx, |window, cx| {
        window.dispatch_action(Box::new(gpui_kit::component::input::Undo), cx)
    });
    vcx.run_until_parked();
    workbench.update(vcx, |wb, cx| {
        assert_eq!(editor.read(cx).text().to_string(), "灯 pin pin");
        assert_eq!(
            wb.editor_bars
                .keyword
                .decorations
                .as_ref()
                .unwrap()
                .get_ranges(cx),
            vec![4..7, 8..11]
        );
        wb.clear_keyword_highlight(cx);
        assert!(wb.editor_bars.keyword.decorations.is_none());
        assert_eq!(
            other.get_ranges(cx),
            std::iter::once(0..3).collect::<Vec<_>>()
        );
    });
    VisualTestContext::update(vcx, |_, cx| other.dispose(cx));
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn persistent_highlight_switches_documents_ignores_ime_and_cancels_stale_work(
    cx: &mut TestAppContext,
) {
    let (workbench, vcx, directory) = mount("pin pin", cx);
    let first = workbench.read_with(vcx, |wb, _| {
        wb.active_tab().unwrap().editor.entity().clone()
    });
    workbench.update(vcx, |wb, cx| wb.toggle_keyword_highlight(cx));
    vcx.run_until_parked();
    let old_layer = workbench.read_with(vcx, |wb, _| {
        wb.editor_bars.keyword.decorations.clone().unwrap()
    });
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.new_untitled_tab(window, cx);
            let editor = wb.active_tab().unwrap().editor.entity().clone();
            editor.update(cx, |state, cx| {
                state.set_value("x pin".to_string(), window, cx);
                state.set_selected_range(0..0, cx);
                state.set_readonly(true, cx);
            });
            wb.sync_keyword_highlight(cx);
        })
    });
    vcx.run_until_parked();
    workbench.read_with(vcx, |wb, cx| {
        assert!(old_layer.get_ranges(cx).is_empty());
        assert_eq!(
            wb.editor_bars
                .keyword
                .decorations
                .as_ref()
                .unwrap()
                .get_ranges(cx),
            std::iter::once(2..5).collect::<Vec<_>>()
        );
        assert_eq!(first.read(cx).text().to_string(), "pin pin");
    });
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            let editor = wb.active_tab().unwrap().editor.entity().clone();
            editor.update(cx, |state, cx| {
                state.set_readonly(false, cx);
                state.replace_and_mark_text_in_range(None, "拼", None, window, cx);
            });
            wb.sync_keyword_highlight(cx);
            assert!(wb.editor_bars.keyword.decorations.is_none());
            wb.toggle_keyword_highlight(cx);
            wb.clear_keyword_highlight(cx);
            assert_eq!(wb.editor_bars.keyword.keyword.as_deref(), Some("pin"));
            editor.update(cx, |state, cx| {
                state.replace_text_in_range(None, "灯", window, cx)
            });
            wb.sync_keyword_highlight(cx);
            wb.clear_keyword_highlight(cx);
        })
    });
    vcx.run_until_parked();
    workbench.read_with(vcx, |wb, _| {
        assert!(wb.editor_bars.keyword.keyword.is_none());
        assert!(wb.editor_bars.keyword.decorations.is_none());
        assert!(wb.editor_bars.keyword.worker.is_none());
    });
    finish(workbench, vcx, directory);
}
