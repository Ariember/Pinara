use super::*;
use pinara_engine::persistence::AppSettingsStore;

fn blocked_changes(
    wb: &mut PinaraWorkbench,
    window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) {
    let before = wb.settings_ui.config.clone();
    let request = wb.settings_save_request;
    wb.update_app_settings(|s| s.theme = AppThemePreference::Dark, window, cx);
    wb.update_app_settings(|s| s.ui_font_size = 20, window, cx);
    wb.update_app_settings(
        |s| {
            s.ui_font_family = Some("Consolas".into());
            s.editor_font_size = 24;
            s.restore_workspace = false;
            s.keybindings.insert(
                "settings.shortcuts.toggle_settings".into(),
                "ctrl-alt-s".into(),
            );
        },
        window,
        cx,
    );
    wb.reset_all_app_settings(window, cx);
    assert_eq!(
        wb.settings_ui.last_save_error.as_deref(),
        Some(wb.status_notice.as_str())
    );
    wb.clear_workspace_trust_decisions(window, cx);
    assert_eq!(
        wb.settings_ui.last_save_error.as_deref(),
        Some(wb.status_notice.as_str())
    );
    wb.set_language_preference(pinara_core::LanguagePreference::English, window, cx);
    assert_eq!(
        wb.settings_ui.last_save_error.as_deref(),
        Some(wb.status_notice.as_str())
    );
    let trust = wb.cmake_project.trust_state;
    wb.apply_workspace_trust_choice(WorkspaceTrustState::Trusted, true, window, cx);
    assert_eq!(wb.cmake_project.trust_state, trust);
    // Exercise the write boundary independently of the settings mutation guard.
    wb.persist_app_settings(window, cx);
    assert_eq!(wb.settings_ui.config, before);
    assert_eq!(wb.settings_save_request, request);
    assert!(!wb.settings_ui.saving);
    assert_eq!(
        wb.settings_ui.last_save_error.as_deref(),
        Some(wb.status_notice.as_str())
    );
}

fn rejected_file_stays_intact(cx: &mut TestAppContext, source: &str) {
    cx.background_executor.allow_parking();
    let dir = unique_test_dir("settings-write-guard");
    let cfg = test_config(&dir);
    let path = cfg.config_dir.as_ref().unwrap().join("settings.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, source).unwrap();
    let runtime = EngineRuntime::new().unwrap();
    let (workbench, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        ui::init_theme(gpui_kit::component::ThemeMode::Light, cx);
        PinaraWorkbench::new_with_config(
            runtime.clone(),
            None,
            None,
            WorkbenchConfig {
                auto_probe_tools_on_startup: false,
                ..cfg
            },
            window,
            cx,
        )
    });
    pump_until(vcx, 600, |cx| {
        workbench.read_with(cx, |wb, _| wb.settings_ui.config_loaded)
    });
    let load_error = workbench.read_with(vcx, |wb, _| wb.settings_ui.config_load_error.clone());
    assert!(load_error.is_some());
    workbench.update_in(vcx, blocked_changes);
    pump_until(vcx, 600, |cx| {
        workbench.read_with(cx, |wb, _| !wb.settings_ui.saving)
    });
    assert_eq!(std::fs::read(&path).unwrap(), source.as_bytes());
    workbench.read_with(vcx, |wb, _| {
        assert_eq!(wb.settings_ui.config_load_error, load_error)
    });
    let store = AppSettingsStore::new(path.parent().unwrap().to_owned());
    assert!(runtime.handle().block_on(store.load()).is_err());
    assert_eq!(
        std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry
                .file_name()
                .to_string_lossy()
                .contains("settings.toml"))
            .count(),
        1
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn unknown_schema_blocks_theme_font_reset_and_direct_writes(cx: &mut TestAppContext) {
    rejected_file_stays_intact(
        cx,
        "# preserve future settings\r\nschema_version = 999\r\nui_font_size = 19\r\n",
    );
}

#[gpui_kit::test]
fn corrupted_settings_block_theme_font_reset_and_direct_writes(cx: &mut TestAppContext) {
    rejected_file_stays_intact(
        cx,
        "# preserve damaged settings\r\nui_font_family = [broken\r\n",
    );
}

fn loading_then_save(cx: &mut TestAppContext, synchronous_snapshot: bool) {
    cx.background_executor.allow_parking();
    let dir = unique_test_dir("settings-loading-guard");
    let cfg = test_config(&dir);
    let root = cfg.config_dir.clone().unwrap();
    let path = root.join("settings.toml");
    std::fs::create_dir_all(&root).unwrap();
    let source = "# existing user preferences\r\nui_font_size = 19\r\neditor_font_size = 17\r\nshow_bottom_panel_on_startup = false\r\n";
    std::fs::write(&path, source).unwrap();
    let runtime = EngineRuntime::new().unwrap();
    let store = AppSettingsStore::new(root);
    let snapshot = synchronous_snapshot.then(|| runtime.handle().block_on(store.load()));
    let (workbench, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        ui::init_theme(gpui_kit::component::ThemeMode::Light, cx);
        let mut wb = PinaraWorkbench::initialize(
            runtime.clone(),
            None,
            None,
            WorkbenchConfig {
                auto_probe_tools_on_startup: false,
                ..cfg
            },
            snapshot,
            window,
            cx,
        );
        // Neither a completed disk read nor a queued callback has installed the settings yet.
        assert!(!wb.settings_ui.config_loaded);
        blocked_changes(&mut wb, window, cx);
        assert_eq!(std::fs::read(&path).unwrap(), source.as_bytes());
        wb
    });
    pump_until(vcx, 600, |cx| {
        workbench.read_with(cx, |wb, _| wb.settings_ui.config_loaded)
    });
    workbench.read_with(vcx, |wb, _| {
        assert!(wb.settings_ui.config_load_error.is_none());
        assert!(wb.settings_ui.last_save_error.is_none());
        assert_eq!(wb.settings_ui.config.ui_font_size, 19);
        assert_eq!(wb.settings_ui.config.editor_font_size, 17);
    });
    assert_eq!(std::fs::read(&path).unwrap(), source.as_bytes());
    let expected = workbench.update_in(vcx, |wb, window, cx| {
        wb.update_app_settings(|s| s.theme = AppThemePreference::Dark, window, cx);
        wb.update_app_settings(|s| s.ui_font_family = Some("Consolas".into()), window, cx);
        wb.settings_ui.config.clone()
    });
    pump_until(vcx, 600, |cx| {
        workbench.read_with(cx, |wb, _| !wb.settings_ui.saving)
    });
    workbench.read_with(vcx, |wb, _| {
        assert!(wb.settings_ui.last_save_error.is_none())
    });
    assert_eq!(
        runtime.handle().block_on(store.load()).unwrap().settings,
        expected
    );
    workbench.update_in(vcx, |wb, window, cx| wb.reset_all_app_settings(window, cx));
    pump_until(vcx, 600, |cx| {
        workbench.read_with(cx, |wb, _| !wb.settings_ui.saving)
    });
    assert_eq!(
        runtime.handle().block_on(store.load()).unwrap().settings,
        AppSettings::default()
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn pending_async_load_blocks_defaults_then_allows_normal_save(cx: &mut TestAppContext) {
    loading_then_save(cx, false);
}

#[gpui_kit::test]
fn synchronous_snapshot_waits_for_install_then_allows_normal_save(cx: &mut TestAppContext) {
    loading_then_save(cx, true);
}
