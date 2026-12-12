use super::*;

#[gpui_kit::test]
fn only_explicit_opted_in_window_confirmation_can_capture(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let (wb, cx) = setup(cx, &directory);
    let id = dirty_tab(&wb, cx);
    wb.update(cx, |wb, cx| assert!(wb.capture_exit_drafts(cx).is_err()));
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.request_close_tab(id, window, cx);
            assert!(wb.capture_exit_drafts(cx).is_err());
            wb.cancel_pending_close(cx);
        })
    });
    begin_close(&wb, cx);
    wb.update(cx, |wb, cx| {
        wb.settings_ui.config.offer_exit_drafts = false;
        assert!(wb.capture_exit_drafts(cx).is_err());
        wb.settings_ui.config.offer_exit_drafts = true;
        assert!(wb.capture_exit_drafts(cx).is_ok());
    });
    assert!(!directory.has_copy());
}

#[gpui_kit::test]
fn snapshot_rejects_saving_readonly_ime_external_changes_and_new_versions(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let (wb, cx) = setup(cx, &directory);
    let id = dirty_tab(&wb, cx);
    begin_close(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let snapshot = wb.capture_exit_drafts(cx).unwrap();
            assert!(wb.exit_drafts_match(&snapshot, cx));
            wb.tabs.get_mut(&id).unwrap().is_saving = true;
            assert!(wb.capture_exit_drafts(cx).is_err());
            wb.tabs.get_mut(&id).unwrap().is_saving = false;
            wb.tabs
                .get_mut(&id)
                .unwrap()
                .editor
                .set_manual_readonly(true, cx);
            assert!(wb.capture_exit_drafts(cx).is_err());
            wb.tabs
                .get_mut(&id)
                .unwrap()
                .editor
                .set_manual_readonly(false, cx);
            wb.tabs.get_mut(&id).unwrap().meta.disk_metadata.read_only = true;
            assert!(!wb.exit_drafts_match(&snapshot, cx));
            wb.tabs.get_mut(&id).unwrap().meta.disk_metadata.read_only = false;
            wb.tabs.get_mut(&id).unwrap().meta.external_change_detected = true;
            assert!(wb.capture_exit_drafts(cx).is_err());
            wb.tabs.get_mut(&id).unwrap().meta.external_change_detected = false;
            let path = wb.tabs[&id].meta.path.clone();
            wb.tabs.get_mut(&id).unwrap().meta.path = "renamed.c".into();
            assert!(!wb.exit_drafts_match(&snapshot, cx));
            wb.tabs.get_mut(&id).unwrap().meta.path = path;
            wb.workspace_epoch.0 += 1;
            assert!(!wb.exit_drafts_match(&snapshot, cx));
            wb.workspace_epoch.0 -= 1;
            wb.tabs.get_mut(&id).unwrap().meta.version += 1;
            assert!(!wb.exit_drafts_match(&snapshot, cx));
            wb.tabs.get_mut(&id).unwrap().meta.version -= 1;
            wb.tabs[&id].editor.entity().update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "zhong", None, window, cx)
            });
            assert!(wb.capture_exit_drafts(cx).is_err());
            assert!(wb.tabs[&id].editor.is_composing(cx));
        })
    });
}

#[gpui_kit::test]
fn typing_after_confirmation_keeps_every_tab_and_removes_stale_copy(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let (wb, cx) = setup(cx, &directory);
    let id = dirty_tab(&wb, cx);
    begin_close(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let snapshot = wb.capture_exit_drafts(cx).unwrap();
            wb.keep_drafts_and_close(window, cx);
            wb.tabs[&id].editor.entity().update(cx, |state, cx| {
                state.replace_text_in_range(None, " typed later", window, cx)
            });
            assert!(!wb.exit_drafts_match(&snapshot, cx));
        })
    });
    settle(&wb, cx);
    pump_until(cx, 600, |_| !directory.has_copy());
    wb.read_with(cx, |wb, cx| {
        assert_eq!(
            wb.tabs[&id].editor.snapshot_text(cx),
            "unsaved 中🙂 typed later"
        );
        assert!(wb.tabs[&id].meta.is_dirty());
        assert!(wb.pending_close_is_window_close());
    });
}

#[gpui_kit::test]
fn cancelling_then_reopening_same_confirmation_cannot_close_from_old_request(
    cx: &mut TestAppContext,
) {
    let directory = Directory::new();
    let (wb, cx) = setup(cx, &directory);
    let id = dirty_tab(&wb, cx);
    begin_close(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.keep_drafts_and_close(window, cx);
            let generation = wb.exit_drafts.generation;
            wb.cancel_pending_close(cx);
            assert_ne!(wb.exit_drafts.generation, generation);
            assert!(!wb.handle_window_should_close(window, cx));
            assert!(!wb.exit_drafts.accepts(generation));
        })
    });
    settle(&wb, cx);
    cx.run_until_parked();
    wb.read_with(cx, |wb, cx| {
        assert_eq!(wb.tabs[&id].editor.snapshot_text(cx), "unsaved 中🙂");
        assert!(wb.tabs[&id].meta.is_dirty());
        assert!(wb.pending_close_is_window_close());
    });
    assert!(!directory.has_copy());
}

#[gpui_kit::test]
fn existing_copy_leaves_window_and_unsaved_text(cx: &mut TestAppContext) {
    let directory = Directory::new();
    directory.save();
    let bytes = std::fs::read(directory.0.join("state/exit-drafts/drafts.json")).unwrap();
    let (wb, cx) = setup(cx, &directory);
    let id = dirty_tab(&wb, cx);
    begin_close(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| wb.keep_drafts_and_close(window, cx))
    });
    settle(&wb, cx);
    assert_eq!(
        std::fs::read(directory.0.join("state/exit-drafts/drafts.json")).unwrap(),
        bytes
    );
    wb.read_with(cx, |wb, cx| {
        assert_eq!(wb.tabs[&id].editor.snapshot_text(cx), "unsaved 中🙂");
        assert!(wb.tabs[&id].meta.is_dirty());
        assert!(wb.pending_close_is_window_close());
    });
}

#[gpui_kit::test]
fn filesystem_error_keeps_original_window_and_unsaved_buffer(cx: &mut TestAppContext) {
    let directory = Directory::new();
    std::fs::write(directory.0.join("state"), b"obstruction").unwrap();
    let (wb, cx) = setup(cx, &directory);
    let id = dirty_tab(&wb, cx);
    begin_close(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| wb.keep_drafts_and_close(window, cx))
    });
    settle(&wb, cx);
    wb.read_with(cx, |wb, cx| {
        assert_eq!(wb.tabs[&id].editor.snapshot_text(cx), "unsaved 中🙂");
        assert!(wb.tabs[&id].meta.is_dirty());
        assert!(wb.pending_close_is_window_close());
        assert!(wb.exit_drafts.notice.is_some());
    });
    assert_eq!(
        std::fs::read(directory.0.join("state")).unwrap(),
        b"obstruction"
    );
    assert!(!directory.has_copy());
}

#[gpui_kit::test]
fn successful_confirmed_copy_uses_normal_close_chain(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let (wb, cx) = setup(cx, &directory);
    dirty_tab(&wb, cx);
    begin_close(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| wb.keep_drafts_and_close(window, cx))
    });
    settle(&wb, cx);
    assert!(directory.has_copy());
    wb.read_with(cx, |wb, _| {
        assert!(wb.tabs.is_empty());
        assert!(wb.pending_close.is_none());
    });
    let runtime = EngineRuntime::new().unwrap();
    let actual = runtime.handle().block_on(async {
        let presence = directory.store().inspect(CancelToken::new()).await.unwrap();
        directory
            .store()
            .load(presence, CancelToken::new())
            .await
            .unwrap()
    });
    assert_eq!(actual.documents.len(), 1);
    assert_eq!(actual.documents[0].text, "unsaved 中🙂");
}
