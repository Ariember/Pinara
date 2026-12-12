use super::*;

fn preview() -> Preview {
    let import = PreferenceImport::parse("version = 1\n[preferences]\ntab_width = 2").unwrap();
    let changes = import.changes(&AppSettings::default()).unwrap();
    Preview { import, changes }
}

#[test]
fn preference_transfer_preview_requires_review_after_a_target_field_changes() {
    let mut preview = preview();
    let mut current = AppSettings::default();
    assert!(!preview.refresh(&current).unwrap());
    current.tab_width = 8;
    assert!(preview.refresh(&current).unwrap());
    assert_eq!(preview.changes[0].before, "8");
    assert!(!preview.refresh(&current).unwrap());
    assert_eq!(preview.import.merge(&current).unwrap().tab_width, 2);
}

#[test]
fn preference_transfer_unrelated_changes_are_preserved_without_invalidating_review() {
    let mut preview = preview();
    let current = AppSettings {
        editor_font_size: 22,
        terminal_shell: Some("pwsh".into()),
        ..AppSettings::default()
    };
    assert!(!preview.refresh(&current).unwrap());
    let merged = preview.import.merge(&current).unwrap();
    assert_eq!(merged.editor_font_size, 22);
    assert_eq!(merged.terminal_shell, current.terminal_shell);
}

#[test]
fn preference_transfer_cancel_invalidates_generation_and_discards_preview() {
    let cancel = CancelToken::new();
    let mut state = PreferenceTransfer {
        worker: Some(Worker {
            cancel: cancel.clone(),
            _task: Task::ready(()),
        }),
        preview: Some(preview()),
        notice: Some("old".into()),
        ..Default::default()
    };
    let generation = state.generation;
    assert!(state.accepts(generation));
    state.cancel();
    assert!(cancel.is_cancelled());
    assert!(!state.accepts(generation));
    assert!(state.preview.is_none());
    assert!(state.notice.is_none());
    assert!(!state.busy());
    state.worker = Some(Worker {
        cancel: CancelToken::new(),
        _task: Task::ready(()),
    });
    assert!(!state.accepts(generation));
    assert!(state.accepts(state.generation));
}

#[test]
fn preference_transfer_drop_cancels_background_worker() {
    let cancel = CancelToken::new();
    let state = PreferenceTransfer {
        worker: Some(Worker {
            cancel: cancel.clone(),
            _task: Task::ready(()),
        }),
        ..Default::default()
    };
    drop(state);
    assert!(cancel.is_cancelled());
}

#[gpui_kit::test]
fn preference_transfer_workbench_confirmation_load_guard_and_save_errors(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::{AppContext as _, VisualTestContext};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    cx.background_executor.allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::init_theme(gpui_kit::component::ThemeMode::Light, cx);
    });
    let root = std::env::temp_dir().join(format!(
        "pinara-preference-ui-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&root).unwrap();
    let path = root.join("settings.toml");
    let original = "schema_version = 1\nterminal_enabled = false\ngit_enabled = false\nlsp_module_enabled = false\nembedded_module_enabled = false\n";
    std::fs::write(&path, original).unwrap();
    let mut workbench = None;
    let (_, vcx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            PinaraWorkbench::new_with_config(
                pinara_engine::EngineRuntime::new().unwrap(),
                None,
                None,
                crate::workbench::WorkbenchConfig {
                    config_dir: Some(root.clone()),
                    auto_probe_tools_on_startup: false,
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        workbench = Some(view.clone());
        gpui_kit::base::Root::new(view, window, cx)
    });
    let workbench = workbench.unwrap();
    for _ in 0..400 {
        vcx.run_until_parked();
        if workbench.read_with(vcx, |wb, _| wb.settings_ui.config_loaded) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(workbench.read_with(vcx, |wb, _| wb.settings_ui.config_loaded));
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.settings_ui.search_query = "format".into();
            wb.import_preferences(window, cx);
            assert!(wb.settings_ui.search_query.is_empty());
            assert_eq!(wb.settings_ui.active_page, SettingsPage::General);
        });
    });
    vcx.simulate_path_prompt_response(|_| None);
    vcx.run_until_parked();
    workbench.read_with(vcx, |wb, _| {
        assert!(!wb.preference_transfer.busy());
        assert!(wb.preference_transfer.preview.is_none());
        assert!(wb.preference_transfer.notice.is_none());
    });
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| wb.export_preferences(window, cx));
    });
    vcx.simulate_new_path_selection(|_| None);
    vcx.run_until_parked();
    workbench.read_with(vcx, |wb, _| {
        assert!(!wb.preference_transfer.busy());
        assert!(wb.preference_transfer.notice.is_none());
    });
    let transfer = root.join("transfer.toml");
    std::fs::write(&transfer, "version = 1\n[preferences]\ntab_width = 2\nformat_on_save = true\nauto_save = 'after_delay'").unwrap();
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| wb.import_preferences(window, cx));
    });
    vcx.simulate_path_prompt_response(|_| Some(vec![transfer]));
    for _ in 0..400 {
        vcx.run_until_parked();
        if workbench.read_with(vcx, |wb, _| !wb.preference_transfer.busy()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            let original_settings = wb.settings_ui.config.clone();
            assert!(wb.preference_transfer.preview.is_some());
            assert!(wb.render_preference_transfer_preview(cx).is_some());
            assert_eq!(wb.settings_ui.config, original_settings);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
            let request = wb.settings_save_request;
            wb.settings_ui.config_load_error = Some("load failed".into());
            wb.confirm_preference_import(window, cx);
            assert_eq!(wb.settings_save_request, request);
            assert_eq!(wb.settings_ui.config, original_settings);
            wb.settings_ui.config_load_error = None;
            wb.settings_ui.config.tab_width = 8;
            wb.confirm_preference_import(window, cx);
            assert_eq!(wb.settings_save_request, request);
            assert_eq!(wb.settings_ui.config.tab_width, 8);
            assert_eq!(
                wb.preference_transfer.preview.as_ref().unwrap().changes[0].before,
                "8"
            );
            wb.settings_ui.config.editor_font_size = 22;
            wb.confirm_preference_import(window, cx);
            assert_eq!(wb.settings_ui.config.tab_width, 2);
            assert_eq!(wb.settings_ui.config.editor_font_size, 22);
            assert_eq!(wb.settings_ui.config.auto_save, original_settings.auto_save);
            assert!(!wb.settings_ui.config.format_on_save);
            assert!(wb.preference_transfer.preview.is_none());
            assert_eq!(wb.settings_save_request, request + 1);
            wb.open_settings_modal(Some(SettingsPage::General), window, cx);
        });
        window.refresh();
        window.draw(cx).clear(cx);
    });
    for _ in 0..400 {
        vcx.run_until_parked();
        if workbench.read_with(vcx, |wb, _| !wb.settings_ui.saving) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    workbench.read_with(vcx, |wb, _| {
        assert!(!wb.settings_ui.saving);
        assert!(wb.settings_ui.last_save_error.is_none());
    });
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("tab_width = 2"));
    assert!(saved.contains("editor_font_size = 22"));
    // A real persistence failure must remain visible after applying the preview.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            let import =
                PreferenceImport::parse("version = 1\n[preferences]\ntab_width = 3").unwrap();
            let changes = import.changes(&wb.settings_ui.config).unwrap();
            wb.preference_transfer.preview = Some(Preview { import, changes });
            wb.confirm_preference_import(window, cx);
        });
    });
    for _ in 0..400 {
        vcx.run_until_parked();
        if workbench.read_with(vcx, |wb, _| !wb.settings_ui.saving) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    workbench.read_with(vcx, |wb, _| {
        assert!(!wb.settings_ui.saving);
        assert!(wb.settings_ui.last_save_error.is_some());
    });
    std::fs::remove_dir_all(root).unwrap();
}
