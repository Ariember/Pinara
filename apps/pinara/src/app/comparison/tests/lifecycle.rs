use super::*;

#[test]
fn comparison_autosave_guard_survives_reset_and_older_save_completion() {
    let mut meta = DocumentMeta::new_untitled(DocumentId(1), "draft".into(), LineEnding::Lf);
    meta.version = 4;
    meta.saved_version = 1;
    let mut state = ComparisonState {
        restored_after_version: Some(4),
        ..Default::default()
    };
    assert!(state.blocks_auto_save(&meta));
    state.reset_diff();
    meta.saved_version = 4;
    assert!(state.blocks_auto_save(&meta));
    meta.version = 7;
    assert!(state.blocks_auto_save(&meta));
    meta.saved_version = 7;
    assert!(!state.blocks_auto_save(&meta));
}

#[gpui_kit::test]
fn comparison_restore_requires_manual_save_even_after_editing_and_closing_preview(
    cx: &mut TestAppContext,
) {
    let (wb, vcx, dir) = workbench(cx, "comparison-no-autosave");
    let path = dir.join("working.txt");
    std::fs::write(&path, "working\n").unwrap();
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.open_path(path.clone(), window, cx);
        })
    });
    pump_until(vcx, 100, |cx| {
        wb.read_with(cx, |wb, _| wb.active_tab_id_live().is_some())
    });
    let doc = wb.read_with(vcx, |wb, _| wb.active_tab_id_live().unwrap());
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.settings_ui.config.auto_save = AutoSaveMode::AfterDelay;
            wb.settings_ui.config.format_on_save = false;
            install(wb, doc, "snapshot\n", window, cx);
            wb.restore_comparison_hunk(window, cx);
        })
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let tab = &wb.tabs[&doc];
            assert!(tab.meta.is_dirty());
            assert_eq!(tab.editor.snapshot_text(cx), "snapshot\n");
            wb.autosave_document(doc, window, cx);
            assert!(!wb.tabs[&doc].is_saving);
            wb.tabs[&doc]
                .editor
                .replace_selected_text("more".into(), window, cx);
        })
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.tabs.get_mut(&doc).unwrap().set_comparison(None);
            assert!(
                wb.tabs[&doc]
                    .comparison
                    .blocks_auto_save(&wb.tabs[&doc].meta)
            );
            wb.settings_ui.config.auto_save = AutoSaveMode::OnTabSwitch;
            wb.new_untitled_tab(window, cx);
            assert!(!wb.tabs[&doc].is_saving);
        })
    });
    vcx.run_until_parked();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "working\n");
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.save_document(doc, false, window, cx);
        })
    });
    pump_until(vcx, 100, |cx| {
        wb.read_with(cx, |wb, _| {
            !wb.tabs[&doc].is_saving && !wb.tabs[&doc].meta.is_dirty()
        })
    });
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "snapshot\nmore");
    wb.read_with(vcx, |wb, _| {
        assert!(
            !wb.tabs[&doc]
                .comparison
                .blocks_auto_save(&wb.tabs[&doc].meta)
        )
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn comparison_replacing_snapshot_cancels_worker_and_never_applies_old_result(
    cx: &mut TestAppContext,
) {
    let (wb, vcx, dir) = workbench(cx, "comparison-cancel");
    let doc = VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let doc = wb.new_untitled_tab(window, cx);
            let left = EditorAdapter::new_with_text("first".into(), None, window, cx);
            wb.tabs
                .get_mut(&doc)
                .unwrap()
                .set_comparison(Some((left, "first".into())));
            wb.ensure_comparison(doc, cx);
            let cancel = wb.tabs[&doc]
                .comparison
                .worker
                .as_ref()
                .unwrap()
                .cancel
                .clone();
            let left = EditorAdapter::new_with_text("second🙂".into(), None, window, cx);
            wb.tabs
                .get_mut(&doc)
                .unwrap()
                .set_comparison(Some((left, "second".into())));
            assert!(cancel.is_cancelled());
            wb.ensure_comparison(doc, cx);
            doc
        })
    });
    pump_until(vcx, 100, |cx| {
        wb.read_with(cx, |wb, _| wb.tabs[&doc].comparison.result.is_some())
    });
    wb.read_with(vcx, |wb, _| {
        assert_eq!(
            wb.tabs[&doc].comparison.result.as_ref().unwrap().old,
            "second🙂"
        )
    });
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let tab = wb.tabs.get_mut(&doc).unwrap();
            tab.comparison.selected = Some(0);
            // Mutate before InputEvent::Change advances DocumentMeta::version.
            tab.editor.replace_selected_text("typed".into(), window, cx);
            assert_eq!(
                restore(tab, window, cx),
                Err(tr!("editor.comparison.stale"))
            );
            assert_eq!(tab.editor.snapshot_text(cx), "typed");
            wb.step_comparison(false, window, cx);
            assert_eq!(wb.tabs[&doc].editor.selected_byte_range(cx), 5..5);
        })
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let left = EditorAdapter::new_with_text("third".into(), None, window, cx);
            wb.tabs
                .get_mut(&doc)
                .unwrap()
                .set_comparison(Some((left, "third".into())));
            wb.ensure_comparison(doc, cx);
            let cancel = wb.tabs[&doc]
                .comparison
                .worker
                .as_ref()
                .unwrap()
                .cancel
                .clone();
            wb.tabs.get_mut(&doc).unwrap().set_comparison(None);
            assert!(cancel.is_cancelled());
            assert!(wb.tabs[&doc].comparison.result.is_none());
        });
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn comparison_toolbar_switches_real_rendered_modes_without_replacing_editor(
    cx: &mut TestAppContext,
) {
    let (wb, vcx, dir) = workbench(cx, "comparison-toolbar");
    let doc = VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let doc = wb.new_untitled_tab(window, cx);
            wb.tabs[&doc]
                .editor
                .replace_selected_text("new\nextra\n".into(), window, cx);
            doc
        })
    });
    vcx.run_until_parked();
    let editor_id = VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            install(wb, doc, "old\n", window, cx);
            cx.notify();
            wb.tabs[&doc].editor.entity().entity_id()
        })
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        window.draw(cx).clear(cx);
        window.click(("comparison-layout", doc.0), cx);
    });
    vcx.run_until_parked();
    wb.read_with(vcx, |wb, _| {
        assert!(wb.settings_ui.config.diff_inline);
        assert_eq!(wb.tabs[&doc].editor.entity().entity_id(), editor_id);
        assert_eq!(wb.tabs[&doc].comparison.rows.len(), 3);
    });
    VisualTestContext::update(vcx, |window, cx| {
        window.draw(cx).clear(cx);
        window.click(("comparison-next", doc.0), cx);
    });
    vcx.run_until_parked();
    wb.read_with(vcx, |wb, cx| {
        assert_eq!(wb.tabs[&doc].editor.selected_byte_range(cx), 0..10)
    });
    let _ = std::fs::remove_dir_all(dir);
}
