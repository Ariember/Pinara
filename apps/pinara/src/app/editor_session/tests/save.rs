use super::*;

fn drain(session: &mut EditorSession) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut notified = false;
    while session.pending_save.borrow().is_some() {
        assert!(Instant::now() < deadline, "session write did not finish");
        notified |= session.poll_save();
        std::thread::sleep(Duration::from_millis(1));
    }
    notified
}

#[test]
fn failed_first_write_retries_identical_state_and_reads_real_file() {
    let directory = Directory::new();
    let runtime = EngineRuntime::new().unwrap();
    let mut session = EditorSession::new(Some(&directory.0.join("config")));
    session.state.remember(directory.file("路径🙂.c"), false);
    let state = session.state.clone();
    let parent = session.store.path().parent().unwrap().to_path_buf();
    std::fs::write(&parent, "block directory creation").unwrap();

    session.save(&runtime.handle(), true);
    assert!(session.persisted.is_none());
    assert_eq!(session.pending_state.as_ref(), Some(&state));
    assert!(drain(&mut session));
    assert!(session.persisted.is_none());
    assert!(session.pending_state.is_none());

    std::fs::remove_file(parent).unwrap();
    session.save(&runtime.handle(), true);
    assert!(session.pending_save.borrow().is_some());
    assert!(!drain(&mut session));
    assert_eq!(session.persisted.as_ref(), Some(&state));
    assert_eq!(
        runtime.handle().block_on(session.store.load()).unwrap(),
        state
    );
    session.save(&runtime.handle(), true);
    assert!(session.pending_save.borrow().is_none());
}

#[test]
fn background_retry_is_delayed_and_only_reports_a_failure_streak_once() {
    let directory = Directory::new();
    let runtime = EngineRuntime::new().unwrap();
    let mut session = EditorSession::new(Some(&directory.0.join("config")));
    let parent = session.store.path().parent().unwrap().to_path_buf();
    std::fs::write(&parent, "blocked").unwrap();
    session.save(&runtime.handle(), false);
    assert!(drain(&mut session));
    for _ in 0..10 {
        session.save(&runtime.handle(), false);
        assert!(session.pending_save.borrow().is_none());
    }
    session.save(&runtime.handle(), true);
    assert!(!drain(&mut session));
    std::fs::remove_file(&parent).unwrap();
    session.retry_after = Some(Instant::now());
    session.save(&runtime.handle(), false);
    assert!(!drain(&mut session));
    assert!(session.retry_after.is_none());
    assert!(!session.save_error_reported);

    session.state.remember(directory.file("next.c"), false);
    let backup = directory.0.join("state-backup");
    std::fs::rename(&parent, &backup).unwrap();
    std::fs::write(&parent, "blocked again").unwrap();
    session.save(&runtime.handle(), false);
    assert!(drain(&mut session));
}

#[test]
fn returning_to_persisted_state_supersedes_an_intermediate_write() {
    let directory = Directory::new();
    let original = directory.save(&[directory.file("private.c")]);
    let runtime = EngineRuntime::new().unwrap();
    let mut session = EditorSession::new(Some(&directory.0.join("config")));
    session.persisted = Some(original.clone());
    session.state = EditorState::default();
    session.save(&runtime.handle(), true);
    session.state = original.clone();
    session.save(&runtime.handle(), true);
    assert_eq!(session.pending_state.as_ref(), Some(&original));
    assert!(!drain(&mut session));
    assert_eq!(
        runtime.handle().block_on(session.store.load()).unwrap(),
        original
    );
}

#[test]
fn latest_clear_wins_over_older_queued_path_snapshots() {
    let directory = Directory::new();
    let runtime = EngineRuntime::new().unwrap();
    let mut session = EditorSession::new(Some(&directory.0.join("config")));
    for i in 0..20 {
        session
            .state
            .remember(directory.0.join(format!("private-{i}.c")), false);
        session.save(&runtime.handle(), true);
    }
    session.state = EditorState::default();
    session.save(&runtime.handle(), true);
    assert!(!drain(&mut session));
    assert_eq!(session.persisted, Some(EditorState::default()));
    assert_eq!(
        runtime.handle().block_on(session.store.load()).unwrap(),
        EditorState::default()
    );
    assert!(
        !std::fs::read_to_string(session.store.path())
            .unwrap()
            .contains("private-")
    );
}

#[test]
fn abandoned_and_superseded_receivers_never_mark_a_snapshot_persisted() {
    let directory = Directory::new();
    let mut session = EditorSession::new(Some(&directory.0.join("config")));
    for outcome in [None, Some(PersistenceWriteOutcome::Superseded)] {
        session.persisted = Some(EditorState::default());
        session.pending_state = Some(EditorState::default());
        let (tx, rx) = tokio::sync::oneshot::channel();
        *session.pending_save.borrow_mut() = Some(rx);
        if let Some(outcome) = outcome {
            tx.send(Ok(outcome)).unwrap();
        } else {
            drop(tx);
        }
        session.poll_save();
        assert!(session.persisted.is_none());
        assert!(session.pending_state.is_none());
        assert!(session.pending_save.borrow().is_none());
        assert!(session.retry_after.is_some());
    }
}

#[gpui_kit::test]
fn repeating_clear_after_io_recovers_removes_private_paths_from_disk(cx: &mut TestAppContext) {
    let directory = Directory::new();
    directory.save(&[directory.file("private.c")]);
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    wb.update(cx, |wb, _| wb.editor_session.ticker = None);
    let parent = directory.store().path().parent().unwrap().to_path_buf();
    let backup = directory.0.join("saved-state");
    std::fs::rename(&parent, &backup).unwrap();
    std::fs::write(&parent, "blocked").unwrap();
    wb.update(cx, |wb, cx| wb.clear_recent(false, cx));
    wb.update(cx, |wb, _| assert!(drain(&mut wb.editor_session)));
    std::fs::remove_file(&parent).unwrap();
    std::fs::rename(&backup, &parent).unwrap();
    let runtime = EngineRuntime::new().unwrap();
    assert!(
        !runtime
            .handle()
            .block_on(directory.store().load())
            .unwrap()
            .recent_files
            .is_empty()
    );
    wb.update(cx, |wb, cx| {
        wb.clear_recent(false, cx);
        assert!(!drain(&mut wb.editor_session));
        wb.settings_ui.config.restore_editor_tabs = false;
        wb.settings_ui.config.remember_recent_folders = false;
        wb.persist_editor_session(cx);
        assert!(!drain(&mut wb.editor_session));
    });
    assert_eq!(
        runtime.handle().block_on(directory.store().load()).unwrap(),
        EditorState::default()
    );
    assert!(
        !std::fs::read_to_string(directory.store().path())
            .unwrap()
            .contains("private.c")
    );
}

fn fail_close(
    wb: &Entity<PinaraWorkbench>,
    cx: &mut VisualTestContext,
    directory: &Directory,
) -> PathBuf {
    wb.update(cx, |wb, _| wb.editor_session.ticker = None);
    let parent = directory.store().path().parent().unwrap().to_path_buf();
    std::fs::write(&parent, "blocked").unwrap();
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.editor_session
                .state
                .remember(directory.0.join("recent.c"), false);
            assert!(!wb.handle_window_should_close(window, cx));
        })
    });
    pump_until(cx, 600, |cx| {
        wb.read_with(cx, |wb, _| !wb.editor_session.closing_write)
    });
    wb.read_with(cx, |wb, _| {
        assert!(wb.editor_session.persisted.is_none());
        assert!(wb.editor_session.pending_save.borrow().is_none());
        assert_eq!(
            wb.status_notice,
            tr!("workbench.editor_session.save_failed")
        );
    });
    wb.update(cx, |wb, cx| {
        assert_eq!(cx.windows().len(), 1);
        assert!(wb.render_session_failure(cx).is_some());
    });
    parent
}

#[gpui_kit::test]
fn failed_close_keeps_window_and_allows_the_next_close_to_retry(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    let parent = fail_close(&wb, cx, &directory);
    std::fs::remove_file(parent).unwrap();
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.close_after_session_failure(false, window, cx);
            assert!(wb.editor_session.closing_write);
            assert!(wb.render_session_failure(cx).is_none());
        })
    });
    pump_until(cx, 600, |cx| {
        wb.read_with(cx, |wb, _| !wb.editor_session.closing_write)
    });
    let runtime = EngineRuntime::new().unwrap();
    assert_eq!(
        runtime
            .handle()
            .block_on(directory.store().load())
            .unwrap()
            .recent_files,
        vec![directory.0.join("recent.c")]
    );
}

#[gpui_kit::test]
fn explicit_skip_closes_despite_persistent_io_failure_and_does_not_claim_a_save(
    cx: &mut TestAppContext,
) {
    let directory = Directory::new();
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.close_after_session_failure(true, window, cx)
        });
    });
    let parent = fail_close(&wb, cx, &directory);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.close_after_session_failure(true, window, cx)
        });
    });
    wb.read_with(cx, |wb, cx| {
        assert!(cx.windows().is_empty());
        assert!(!wb.editor_session.skip_close_save);
        assert!(wb.editor_session.persisted.is_none());
        assert!(wb.editor_session.pending_save.borrow().is_none());
    });
    assert_eq!(std::fs::read_to_string(parent).unwrap(), "blocked");
}

#[gpui_kit::test]
fn explicit_skip_preserves_new_dirty_document_confirmation_and_expires(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    fail_close(&wb, cx, &directory);
    let id = VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let id = wb.new_untitled_tab(window, cx);
            wb.tabs[&id].editor.entity().update(cx, |state, cx| {
                state.replace_text_in_range(None, "新修改🙂", window, cx);
            });
            id
        })
    });
    pump_until(cx, 600, |cx| {
        wb.read_with(cx, |wb, _| wb.tab_strip.has_dirty_tabs())
    });
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.close_after_session_failure(true, window, cx);
            assert!(wb.pending_close.is_some());
            assert!(!wb.editor_session.skip_close_save);
            assert!(!wb.editor_session.closing_write);
            assert_eq!(wb.tabs[&id].editor.snapshot_text(cx), "新修改🙂");
            // Resolving the dirty prompt later must not inherit the earlier skip consent.
            wb.pending_close = None;
            wb.force_close_tab(id, window, cx);
            assert!(wb.finish_editor_session_before_close(window, cx));
        });
    });
    pump_until(cx, 600, |cx| {
        wb.read_with(cx, |wb, _| !wb.editor_session.closing_write)
    });
    wb.update(cx, |wb, cx| {
        assert_eq!(cx.windows().len(), 1);
        assert!(wb.render_session_failure(cx).is_some());
        assert!(!wb.editor_session.skip_close_save);
    });
}
