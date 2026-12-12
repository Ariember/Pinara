use super::*;

#[gpui_kit::test]
fn check_only_notifies_and_restore_adds_dirty_untitled_without_touching_existing(
    cx: &mut TestAppContext,
) {
    let directory = Directory::new();
    directory.save();
    let (wb, cx) = setup(cx, &directory);
    let id = dirty_tab(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.settings_ui.config.offer_exit_drafts = false;
            wb.check_exit_drafts(window, cx);
        })
    });
    settle(&wb, cx);
    wb.read_with(cx, |wb, _| {
        assert_eq!(wb.tabs.len(), 1);
        assert!(wb.exit_drafts.visible);
    });
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| wb.restore_exit_drafts(window, cx))
    });
    settle(&wb, cx);
    wb.read_with(cx, |wb, cx| {
        assert_eq!(wb.tabs.len(), 2);
        assert_eq!(wb.tabs[&id].editor.snapshot_text(cx), "unsaved 中🙂");
        assert!(wb.tabs[&id].meta.is_dirty());
        let restored = wb.active_tab().unwrap();
        assert_ne!(restored.meta.id, id);
        assert!(restored.meta.is_untitled);
        assert!(restored.meta.is_dirty());
        assert!(restored.meta.path.to_string_lossy().contains("源文件.c"));
        assert_eq!(restored.meta.encoding, TextEncoding::Utf16Le { bom: true });
        assert_eq!(restored.meta.line_ending, LineEnding::CrLf);
        assert_eq!(restored.editor.snapshot_text(cx), "中🙂\nsecond\n");
        assert_eq!(restored.editor.cursor_position(cx).character, 2);
        assert!(wb.settings_ui.config.workspace_trust_decisions.is_empty());
    });
    assert!(directory.has_copy());
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| wb.restore_exit_drafts(window, cx))
    });
    settle(&wb, cx);
    assert_eq!(wb.read_with(cx, |wb, _| wb.tabs.len()), 3);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| wb.activate_tab(id, window, cx))
    });
    cx.run_until_parked();
    VisualTestContext::update(cx, |window, cx| {
        window.dispatch_action(Box::new(gpui_kit::component::input::Undo), cx)
    });
    cx.run_until_parked();
    assert_eq!(
        wb.read_with(cx, |wb, cx| wb.tabs[&id].editor.snapshot_text(cx)),
        ""
    );
}

#[gpui_kit::test]
fn clear_needs_explicit_confirmation_and_never_closes_open_buffers(cx: &mut TestAppContext) {
    let directory = Directory::new();
    directory.save();
    let (wb, cx) = setup(cx, &directory);
    let id = dirty_tab(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| wb.check_exit_drafts(window, cx))
    });
    settle(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| wb.clear_exit_drafts(window, cx))
    });
    assert!(directory.has_copy());
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.exit_drafts.confirm_clear = true;
            wb.clear_exit_drafts(window, cx);
        })
    });
    settle(&wb, cx);
    assert!(!directory.has_copy());
    wb.read_with(cx, |wb, cx| {
        assert_eq!(wb.tabs[&id].editor.snapshot_text(cx), "unsaved 中🙂");
        assert!(wb.tabs[&id].meta.is_dirty());
    });
}

#[gpui_kit::test]
fn recovery_rejects_ime_and_close_confirmation_without_mutating_text(cx: &mut TestAppContext) {
    let directory = Directory::new();
    directory.save();
    let (wb, cx) = setup(cx, &directory);
    let id = dirty_tab(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| wb.check_exit_drafts(window, cx))
    });
    settle(&wb, cx);
    begin_close(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.restore_exit_drafts(window, cx);
            assert!(wb.exit_drafts.worker.is_none());
            wb.cancel_pending_close(cx);
            wb.tabs[&id].editor.entity().update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "ni", None, window, cx)
            });
            wb.restore_exit_drafts(window, cx);
            assert!(wb.exit_drafts.worker.is_none());
            assert!(wb.tabs[&id].editor.is_composing(cx));
            assert_eq!(wb.tabs.len(), 1);
        })
    });
}

#[gpui_kit::test]
fn corrupt_package_is_reported_and_kept_until_confirmed_clear(cx: &mut TestAppContext) {
    let directory = Directory::new();
    directory.save();
    std::fs::write(directory.0.join("state/exit-drafts/drafts.json"), b"broken").unwrap();
    let (wb, cx) = setup(cx, &directory);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| wb.check_exit_drafts(window, cx))
    });
    settle(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| wb.restore_exit_drafts(window, cx))
    });
    settle(&wb, cx);
    assert!(directory.has_copy());
    wb.read_with(cx, |wb, _| {
        assert!(wb.tabs.is_empty());
        assert!(wb.exit_drafts.notice.is_some());
    });
}

#[gpui_kit::test]
fn restoring_does_not_autosave_an_existing_named_modified_tab(cx: &mut TestAppContext) {
    let directory = Directory::new();
    directory.save();
    let original = directory.0.join("existing.c");
    std::fs::write(&original, b"disk text").unwrap();
    let (wb, cx) = setup(cx, &directory);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| wb.open_path(original.clone(), window, cx))
    });
    pump_until(cx, 600, |cx| wb.read_with(cx, |wb, _| wb.tabs.len() == 1));
    let id = wb.read_with(cx, |wb, _| wb.active_tab_id().unwrap());
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.tabs[&id].editor.entity().update(cx, |state, cx| {
                state.replace_text_in_range(None, "unsaved ", window, cx)
            });
            wb.settings_ui.config.auto_save = pinara_core::AutoSaveMode::OnTabSwitch;
            wb.check_exit_drafts(window, cx);
        })
    });
    settle(&wb, cx);
    let text = wb.read_with(cx, |wb, cx| wb.tabs[&id].editor.snapshot_text(cx));
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| wb.restore_exit_drafts(window, cx))
    });
    settle(&wb, cx);
    wb.read_with(cx, |wb, cx| {
        assert_eq!(wb.tabs.len(), 2);
        assert!(wb.tabs[&id].meta.is_dirty());
        assert!(!wb.tabs[&id].is_saving);
        assert_eq!(wb.tabs[&id].editor.snapshot_text(cx), text);
        assert!(wb.active_tab().unwrap().meta.is_untitled);
    });
    assert_eq!(std::fs::read(&original).unwrap(), b"disk text");
}
