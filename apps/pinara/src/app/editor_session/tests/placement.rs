use super::*;

#[gpui_kit::test]
fn window_capture_is_opt_in_and_disabling_clears_only_geometry(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let saved = directory.save(&[directory.file("main.c")]);
    let settings_path = directory.0.join("config/settings.toml");
    let settings_bytes = std::fs::read(&settings_path).unwrap();
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.capture_window_placement(window, cx);
            assert!(wb.editor_session.state.window.is_none());
            wb.settings_ui.config.remember_window_position = true;
            let pending = wb.editor_session.pending_state.clone();
            wb.capture_window_placement(window, cx);
            assert!(wb.editor_session.state.window.is_some());
            assert_eq!(wb.editor_session.pending_state, pending);
            wb.persist_editor_session(cx);
            wb.settings_ui.config.remember_window_position = false;
            wb.persist_editor_session(cx);
            assert!(wb.editor_session.state.window.is_none());
            assert_eq!(wb.editor_session.state.tabs, saved.tabs);
        })
    });
    pump_until(cx, 600, |cx| {
        wb.update(cx, |wb, _| {
            wb.editor_session.poll_save();
            wb.editor_session.pending_save.borrow().is_none()
        })
    });
    let runtime = EngineRuntime::new().unwrap();
    let disk = runtime.handle().block_on(directory.store().load()).unwrap();
    assert!(disk.window.is_none());
    assert_eq!(disk.tabs, saved.tabs);
    assert_eq!(std::fs::read(settings_path).unwrap(), settings_bytes);
}

#[gpui_kit::test]
fn hidden_window_does_not_replace_the_last_visible_placement(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    let saved = VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.settings_ui.config.remember_window_position = true;
            wb.capture_window_placement(window, cx);
            wb.editor_session.state.window.clone().unwrap()
        })
    });
    let handle = cx.windows()[0];
    cx.simulate_window_visibility_change(handle, gpui_kit::WindowVisibility::Hidden);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.capture_window_placement(window, cx);
            assert_eq!(wb.editor_session.state.window.as_ref(), Some(&saved));
        })
    });
}

#[gpui_kit::test]
fn startup_preload_is_reused_even_when_the_state_file_is_removed(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let saved = directory.save(&[directory.file("previous.c")]);
    std::fs::remove_file(directory.store().path()).unwrap();
    cx.background_executor.allow_parking();
    let preloaded = saved.clone();
    let (wb, cx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        let mut wb = PinaraWorkbench::new_with_config(
            EngineRuntime::new().unwrap(),
            Some(directory.0.clone()),
            None,
            WorkbenchConfig {
                config_dir: Some(directory.0.join("config")),
                auto_probe_tools_on_startup: false,
                ..WorkbenchConfig::default()
            },
            window,
            cx,
        );
        wb.start_editor_session(false, Some(Ok(preloaded)), window, cx);
        wb
    });
    ready(&wb, cx);
    wb.read_with(cx, |wb, _| {
        assert!(!wb.editor_session.load_failed);
        assert_eq!(wb.editor_session.state.tabs, saved.tabs);
        assert_eq!(wb.editor_session.persisted.as_ref(), Some(&saved));
    });
}

#[gpui_kit::test]
fn window_memory_does_not_overwrite_a_corrupt_session(cx: &mut TestAppContext) {
    let directory = Directory::new();
    std::fs::create_dir_all(directory.store().path().parent().unwrap()).unwrap();
    std::fs::write(directory.store().path(), b"broken window state").unwrap();
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.settings_ui.config.remember_window_position = true;
            wb.capture_window_placement(window, cx);
            wb.persist_editor_session(cx);
            assert!(wb.editor_session.load_failed);
            assert!(wb.editor_session.state.window.is_none());
            assert!(wb.editor_session.pending_save.borrow().is_none());
        })
    });
    assert_eq!(
        std::fs::read(directory.store().path()).unwrap(),
        b"broken window state"
    );
}
