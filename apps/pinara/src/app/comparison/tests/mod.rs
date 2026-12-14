use super::*;
use crate::app::tests::{pump_until, unique_test_dir};
use gpui_kit::component::input::{Redo, Undo};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{EntityInputHandler as _, TestAppContext, VisualTestContext};

mod lifecycle;

#[test]
fn comparison_hunks_roundtrip_exact_bytes_for_unicode_and_line_endings() {
    for (old, new) in [
        ("", "🙂\n"),
        ("中\r\n😀", ""),
        ("a\nb", "a\nb\n"),
        ("前\r中\r\n末\n", "前\r🙂\r\n尾\n"),
        ("same\nold\nsame\nold\n", "same\nnew\nsame\nother\n"),
        ("a\n", "a\nadded\n"),
        ("e\u{301}\n", "é\n"),
        ("", ""),
    ] {
        let diff = model::compute(old.into(), new.into(), &CancelToken::new()).unwrap();
        let mut restored = new.to_string();
        for hunk in diff.hunks.iter().rev() {
            assert!(new.is_char_boundary(hunk.new.start) && new.is_char_boundary(hunk.new.end));
            restored.replace_range(hunk.new.clone(), &old[hunk.old.clone()]);
        }
        assert_eq!(restored, old, "{old:?} against {new:?}");
        for (source, lines) in [(old, &diff.old_lines), (new, &diff.new_lines)] {
            assert_eq!(
                lines
                    .iter()
                    .map(|range| &source[range.clone()])
                    .collect::<String>(),
                source
            );
        }
    }
}

#[test]
fn comparison_collapses_only_equal_runs_and_retains_every_change() {
    let old = (0..40).map(|i| format!("line {i}\n")).collect::<String>();
    let new = old.replace("line 20\n", "中文\n🙂\n");
    let diff = model::compute(old, new, &CancelToken::new()).unwrap();
    for inline in [true, false] {
        let all = diff.visible_rows(inline, false);
        let collapsed = diff.visible_rows(inline, true);
        assert!(collapsed.len() < all.len());
        assert_eq!(
            collapsed.iter().map(|row| row.hidden.max(1)).sum::<usize>(),
            all.len()
        );
        assert_eq!(
            collapsed
                .iter()
                .filter(|row| row.hunk.is_some())
                .collect::<Vec<_>>(),
            all.iter()
                .filter(|row| row.hunk.is_some())
                .collect::<Vec<_>>()
        );
        assert!(collapsed.iter().any(|row| row.hidden > 0));
    }
    assert_eq!(diff.hunks.len(), 1);
    assert_eq!(
        diff.rows.iter().filter(|row| row.hunk == Some(0)).count(),
        3
    );
    assert_eq!(
        diff.side_rows
            .iter()
            .filter(|row| row.hunk == Some(0))
            .count(),
        2
    );
}

#[test]
fn comparison_rejects_unbounded_inputs_cancellation_and_expired_deadlines() {
    for source in [
        "x".repeat(model::MAX_BYTES + 1),
        "x\n".repeat(20_001),
        "x".repeat(16 * 1024 + 1),
    ] {
        assert!(matches!(
            model::compute(source, String::new(), &CancelToken::new()),
            Err(Failure::TooLarge)
        ));
    }
    let cancel = CancelToken::new();
    cancel.cancel();
    assert!(matches!(
        model::compute("a".into(), "b".into(), &cancel),
        Err(Failure::Cancelled)
    ));
    assert!(matches!(
        model::compute_until("a".into(), "b".into(), &CancelToken::new(), Instant::now()),
        Err(Failure::Timeout)
    ));
}

#[test]
fn comparison_navigation_wraps_and_handles_empty_results() {
    assert_eq!(model::step(None, 0, false), None);
    assert_eq!(model::step(None, 3, false), Some(0));
    assert_eq!(model::step(None, 3, true), Some(2));
    assert_eq!(model::step(Some(2), 3, false), Some(0));
    assert_eq!(model::step(Some(0), 3, true), Some(2));
    assert_eq!(model::step(Some(99), 3, true), Some(2));
}

#[test]
fn comparison_intraline_spans_isolate_changed_tokens_and_preserve_utf8_boundaries() {
    let old_url = "git clone https://github.com/fraternity-z/BareBrain.git";
    let new_url = "git clone https://github.com/Ariember/BareBrain.git";
    let (old_s, new_s) = model::compute_intraline_spans(old_url, new_url).unwrap();
    assert_eq!(&old_url[old_s[0].clone()], "fraternity-z");
    assert_eq!(&new_url[new_s[0].clone()], "Ariember");

    let old_c = "\tHAL_UART_Transmit_DMA(&huart1, buf, 16); // 发送🙂";
    let new_c = "\tHAL_UART_Receive_DMA(&huart1, buf, 32); // 接收🙂";
    let (old_c_s, new_c_s) = model::compute_intraline_spans(old_c, new_c).unwrap();
    assert!(
        old_c_s
            .iter()
            .all(|r| old_c.is_char_boundary(r.start) && old_c.is_char_boundary(r.end))
    );
    assert!(
        new_c_s
            .iter()
            .all(|r| new_c.is_char_boundary(r.start) && new_c.is_char_boundary(r.end))
    );
    assert_eq!(&old_c[old_c_s[0].clone()], "Transmit");
    assert_eq!(&new_c[new_c_s[0].clone()], "Receive");

    // Completely unrelated lines skip intraline highlighting so line tint remains clean.
    assert!(model::compute_intraline_spans("abc", "xyz").is_none());

    // Per-section expansion unfolds only the clicked unchanged section.
    let old_doc = (0..30).map(|i| format!("line {i}\n")).collect::<String>();
    let new_doc = old_doc.replace("line 12\n", "changed 12\n");
    let diff = model::compute(old_doc, new_doc, &CancelToken::new()).unwrap();
    assert_eq!(diff.added_lines, 1);
    assert_eq!(diff.removed_lines, 1);
    let collapsed = diff.visible_rows(false, true);
    let first_fold = collapsed
        .iter()
        .find(|r| r.hidden > 0)
        .unwrap()
        .section_start;
    let mut expanded = std::collections::HashSet::new();
    expanded.insert(first_fold);
    let partial = diff.visible_rows_with_expanded(false, true, &expanded);
    assert!(partial.len() > collapsed.len());
    assert!(partial.len() < diff.visible_rows(false, false).len());
}

fn workbench<'a>(
    cx: &'a mut TestAppContext,
    tag: &str,
) -> (Entity<PinaraWorkbench>, &'a mut VisualTestContext, PathBuf) {
    cx.background_executor.allow_parking();
    let dir = unique_test_dir(tag);
    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        PinaraWorkbench::new_with_config(
            EngineRuntime::new().unwrap(),
            None,
            None,
            WorkbenchConfig {
                config_dir: Some(dir.join("config")),
                artifact_cache_dir: Some(dir.join("artifacts")),
                auto_probe_tools_on_startup: false,
                ..Default::default()
            },
            window,
            cx,
        )
    });
    pump_until(vcx, 100, |cx| {
        wb.read_with(cx, |wb, _| wb.settings_ui.config_loaded)
    });
    wb.update(vcx, |wb, _| {
        wb.settings_ui.config.auto_save = AutoSaveMode::Off;
    });
    (wb, vcx, dir)
}

fn install(
    wb: &mut PinaraWorkbench,
    doc: DocumentId,
    old: &str,
    window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) {
    let snapshot = EditorAdapter::new_with_text(old.into(), None, window, cx);
    let tab = wb.tabs.get_mut(&doc).unwrap();
    tab.set_comparison(Some((snapshot, "test snapshot".into())));
    let result = model::compute(
        old.into(),
        tab.editor.snapshot_text(cx),
        &CancelToken::new(),
    )
    .unwrap();
    tab.comparison.key = InputKey::current(tab, cx);
    tab.comparison.result = Some(Arc::new(result));
    tab.comparison.selected = Some(0);
}

#[gpui_kit::test]
fn comparison_restore_preserves_editor_prior_undo_and_snapshot(cx: &mut TestAppContext) {
    let (wb, vcx, dir) = workbench(cx, "comparison-undo");
    let doc = VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let doc = wb.new_untitled_tab(window, cx);
            wb.tabs[&doc]
                .editor
                .replace_selected_text("前\n新🙂\n末\n".into(), window, cx);
            doc
        })
    });
    vcx.run_until_parked();
    let editor_id = VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            install(wb, doc, "前\n旧中\n末\n", window, cx);
            let entity = wb.tabs[&doc].editor.entity().entity_id();
            wb.restore_comparison_hunk(window, cx);
            assert_eq!(wb.tabs[&doc].editor.snapshot_text(cx), "前\n旧中\n末\n");
            assert!(
                wb.tabs[&doc]
                    .comparison
                    .blocks_auto_save(&wb.tabs[&doc].meta)
            );
            entity
        })
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| window.dispatch_action(Box::new(Undo), cx));
    vcx.run_until_parked();
    wb.read_with(vcx, |wb, cx| {
        assert_eq!(wb.tabs[&doc].editor.snapshot_text(cx), "前\n新🙂\n末\n");
        assert_eq!(wb.tabs[&doc].editor.entity().entity_id(), editor_id);
        assert_eq!(
            wb.tabs[&doc]
                .disk_snapshot
                .as_ref()
                .unwrap()
                .snapshot_text(cx),
            "前\n旧中\n末\n"
        );
    });
    VisualTestContext::update(vcx, |window, cx| window.dispatch_action(Box::new(Undo), cx));
    vcx.run_until_parked();
    assert_eq!(
        wb.read_with(vcx, |wb, cx| wb.tabs[&doc].editor.snapshot_text(cx)),
        ""
    );
    for _ in 0..2 {
        VisualTestContext::update(vcx, |window, cx| window.dispatch_action(Box::new(Redo), cx));
        vcx.run_until_parked();
    }
    assert_eq!(
        wb.read_with(vcx, |wb, cx| wb.tabs[&doc].editor.snapshot_text(cx)),
        "前\n旧中\n末\n"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn comparison_restore_refuses_readonly_ime_and_stale_text(cx: &mut TestAppContext) {
    let (wb, vcx, dir) = workbench(cx, "comparison-guards");
    let doc = VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let doc = wb.new_untitled_tab(window, cx);
            wb.tabs[&doc]
                .editor
                .replace_selected_text("新🙂\n".into(), window, cx);
            doc
        })
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            install(wb, doc, "旧中\n", window, cx);
            let tab = wb.tabs.get_mut(&doc).unwrap();
            tab.editor.set_manual_readonly(true, cx);
            assert_eq!(
                restore(tab, window, cx),
                Err(tr!("editor.comparison.readonly"))
            );
            tab.editor.set_manual_readonly(false, cx);
            tab.meta.disk_metadata.read_only = true;
            assert_eq!(
                restore(tab, window, cx),
                Err(tr!("editor.comparison.readonly"))
            );
            tab.meta.disk_metadata.read_only = false;
            tab.editor
                .entity()
                .update(cx, |state, cx| state.set_readonly(true, cx));
            assert_eq!(
                restore(tab, window, cx),
                Err(tr!("editor.comparison.readonly"))
            );
            tab.editor
                .entity()
                .update(cx, |state, cx| state.set_readonly(false, cx));
            tab.editor.entity().update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "拼", Some(0..1), window, cx);
            });
            let composing = tab.editor.snapshot_text(cx);
            assert_eq!(
                restore(tab, window, cx),
                Err(tr!("editor.comparison.composing"))
            );
            assert_eq!(tab.editor.snapshot_text(cx), composing);
            tab.editor
                .entity()
                .update(cx, |state, cx| state.unmark_text(window, cx));
            assert_eq!(
                restore(tab, window, cx),
                Err(tr!("editor.comparison.stale"))
            );
            assert_eq!(tab.editor.snapshot_text(cx), composing);
            assert_eq!(
                tab.disk_snapshot.as_ref().unwrap().snapshot_text(cx),
                "旧中\n"
            );
        })
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn comparison_background_result_and_modes_keep_live_editor_and_ignore_folding(
    cx: &mut TestAppContext,
) {
    let (wb, vcx, dir) = workbench(cx, "comparison-background");
    let doc = VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let doc = wb.new_untitled_tab(window, cx);
            wb.tabs[&doc]
                .editor
                .replace_selected_text("new\nmore\n".into(), window, cx);
            let left = EditorAdapter::new_with_text("old\n".into(), None, window, cx);
            wb.tabs
                .get_mut(&doc)
                .unwrap()
                .set_comparison(Some((left, "snapshot".into())));
            doc
        })
    });
    vcx.run_until_parked();
    wb.update(vcx, |wb, cx| wb.ensure_comparison(doc, cx));
    pump_until(vcx, 100, |cx| {
        wb.read_with(cx, |wb, _| wb.tabs[&doc].comparison.result.is_some())
    });
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let id = wb.tabs[&doc].editor.entity().entity_id();
            let result = wb.tabs[&doc].comparison.result.as_ref().unwrap().clone();
            let layout_version = wb.tabs[&doc]
                .editor
                .entity()
                .read(cx)
                .display_map()
                .version();
            wb.tabs[&doc].editor.entity().update(cx, |editor, cx| {
                editor.fold_all(cx);
                editor.set_soft_wrap(true, window, cx);
            });
            assert_ne!(
                wb.tabs[&doc]
                    .editor
                    .entity()
                    .read(cx)
                    .display_map()
                    .version(),
                layout_version
            );
            wb.ensure_comparison(doc, cx);
            assert!(Arc::ptr_eq(
                &result,
                wb.tabs[&doc].comparison.result.as_ref().unwrap()
            ));
            assert!(wb.tabs[&doc].comparison.worker.is_none());
            wb.step_comparison(false, window, cx);
            assert_eq!(wb.tabs[&doc].comparison.selected, Some(0));
            for inline in [false, true] {
                wb.settings_ui.config.diff_inline = inline;
                let editor = wb.tabs[&doc].editor.render_element(false, cx);
                let _ = wb.render_comparison(doc, editor, cx);
                let rows = &wb.tabs[&doc].comparison.rows;
                assert_eq!(rows.len(), if inline { 3 } else { 2 });
                assert_eq!(wb.tabs[&doc].editor.entity().entity_id(), id);
            }
            cx.notify();
        });
        window.draw(cx).clear(cx);
    });
    let _ = std::fs::remove_dir_all(dir);
}
