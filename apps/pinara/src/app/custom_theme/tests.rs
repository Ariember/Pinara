use super::*;

#[test]
fn custom_theme_save_reuses_exact_selection_and_copies_stale_preview() {
    let theme = parse_vscode_theme(r##"{"colors":{"editor.background":"#135"}}"##).unwrap();
    let mut library = CustomThemeLibrary::default();
    let id = save_selection(
        &mut library,
        theme,
        Some(CustomThemeAppearance::Light),
        false,
    )
    .unwrap();
    let selected = library.themes[0].clone();
    assert_eq!(
        save_selection(
            &mut library,
            selected.clone(),
            Some(CustomThemeAppearance::Dark),
            false
        )
        .unwrap(),
        id
    );
    assert_eq!(library.themes.len(), 1);
    library.remove(&id);
    let other = parse_vscode_theme(r##"{"colors":{"editor.background":"#246"}}"##).unwrap();
    assert_eq!(library.save_copy(other).unwrap(), id);
    let copy = save_selection(
        &mut library,
        selected,
        Some(CustomThemeAppearance::Light),
        false,
    )
    .unwrap();
    assert_ne!(copy, id);
    assert_eq!(
        library.active(CustomThemeAppearance::Light).unwrap().colors["editor.background"],
        "#113355ff"
    );
    assert_eq!(library.themes[0].colors["editor.background"], "#224466ff");
}

#[tokio::test]
async fn custom_theme_file_read_is_bounded_and_never_modifies_source() {
    let root = std::env::temp_dir().join(format!("pinara-custom-theme-{}", std::process::id()));
    tokio::fs::create_dir_all(&root).await.unwrap();
    let path = root.join("local.jsonc");
    let source = "{/*自定义*/\"colors\":{\"editor.foreground\":\"#1234\",},}";
    tokio::fs::write(&path, source).await.unwrap();
    let theme = read_theme_file(&path).await.unwrap();
    assert_eq!(theme.colors["editor.foreground"], "#11223344");
    assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), source);
    tokio::fs::write(&path, [0xff, 0xfe, 0x00]).await.unwrap();
    assert!(read_theme_file(&path).await.is_err());
    tokio::fs::write(&path, vec![b' '; MAX_THEME_BYTES + 1])
        .await
        .unwrap();
    assert!(read_theme_file(&path).await.is_err());
    assert!(read_theme_file(&root).await.is_err());
    assert!(read_theme_file(&root.join("missing.json")).await.is_err());
    assert!(read_theme_file(Path::new("relative.json")).await.is_err());
    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[gpui_kit::test]
fn custom_theme_cancellation_invalidates_pending_generation(cx: &mut gpui_kit::TestAppContext) {
    let mut state = CustomThemeUiState::default();
    let first = state.generation;
    let cancel = CancelToken::new();
    state.worker = Some(ImportWorker {
        cancel: cancel.clone(),
        _task: cx.background_executor.spawn(std::future::pending()),
    });
    assert!(state.accepts(first));
    state.cancel();
    assert!(cancel.is_cancelled());
    assert_ne!(state.generation, first);
    assert!(!state.accepts(first));
    assert!(!state.busy());
    let cancel = CancelToken::new();
    state.worker = Some(ImportWorker {
        cancel: cancel.clone(),
        _task: cx.background_executor.spawn(std::future::pending()),
    });
    drop(state);
    assert!(cancel.is_cancelled());
}

#[gpui_kit::test]
fn custom_theme_workbench_preview_apply_delete_and_stale_import(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::component::{ActiveTheme as _, ThemeMode};
    use gpui_kit::{AppContext as _, VisualTestContext};
    cx.background_executor.allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::init_theme(ThemeMode::Light, cx);
    });
    let root = std::env::temp_dir().join(format!(
        "pinara_theme_workbench_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("settings.toml"), "schema_version = 1\nterminal_enabled = false\ngit_enabled = false\nlsp_module_enabled = false\nembedded_module_enabled = false\n").unwrap();
    let runtime = pinara_engine::EngineRuntime::new().unwrap();
    let mut workbench = None;
    let (_, vcx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            PinaraWorkbench::new_with_config(
                runtime,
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
            wb.settings_ui.config.theme = pinara_core::AppThemePreference::Light;
            crate::ui::apply_theme_settings(&wb.settings_ui.config, window.appearance(), cx);
            let original = cx.theme().background;
            let preview = parse_vscode_theme(r##"{"name":"Preview only","colors":{"editor.background":"#123456","editor.foreground":"#abcdef"}}"##).unwrap();
            wb.custom_theme_ui.preview = Some(preview.clone());
            wb.settings_ui.open = true;
            wb.settings_ui.active_page = crate::panels::settings::SettingsPage::Appearance;
            assert_eq!(cx.theme().background,original);
            wb.save_custom_theme(Some(CustomThemeAppearance::Light),false,window,cx);
            assert_eq!(cx.theme().background,crate::ui::custom_theme::color("#123456ff").unwrap());
            let partial = parse_vscode_theme(r##"{"colors":{"editor.foreground":"#246"}}"##).unwrap();
            let preview_config = crate::ui::custom_theme::preview_config(&partial,&wb.settings_ui.config,false,cx);
            assert_eq!(preview_config.highlight.unwrap().editor_background,Some(original));
            assert!(wb.settings_ui.config.custom_themes.dark.is_none());
            let id = wb.settings_ui.config.custom_themes.light.clone().unwrap();
            wb.remove_custom_theme(&id,window,cx);
            assert_eq!(cx.theme().background,original);
            assert!(wb.settings_ui.config.custom_themes.light.is_none());
            assert!(wb.custom_theme_ui.preview.is_none());
            let old_generation = wb.custom_theme_ui.generation;
            wb.custom_theme_ui.cancel();
            wb.finish_custom_theme_import(old_generation,Ok(preview.clone()),cx);
            assert!(wb.custom_theme_ui.preview.is_none());
            wb.edit_custom_theme(None, window, cx);
            let fields = wb.custom_theme_ui.editor.as_ref().unwrap().inputs.clone();
            fields[0].update(cx, |field, cx| field.set_value("实验室配色", window, cx));
            fields[1].update(cx, |field, cx| field.set_value("#12345", window, cx));
            wb.preview_custom_theme_edit(cx);
            assert!(wb.custom_theme_ui.preview.is_none());
            assert!(wb.custom_theme_ui.notice.is_some());
            wb.save_custom_theme(Some(CustomThemeAppearance::Light), false, window, cx);
            assert!(wb.settings_ui.config.custom_themes.themes.is_empty());
            fields[1].update(cx, |field, cx| field.set_value("#246", window, cx));
            wb.preview_custom_theme_edit(cx);
            assert_eq!(wb.custom_theme_ui.preview.as_ref().unwrap().name, "实验室配色");
            assert_eq!(cx.theme().background, original);
            assert!(wb.settings_ui.config.custom_themes.themes.is_empty());
            wb.save_custom_theme(None, false, window, cx);
            assert_eq!(cx.theme().background, original);
            let id = wb.settings_ui.config.custom_themes.themes[0].id.clone();
            assert!(wb.settings_ui.config.custom_themes.light.is_none());

            wb.edit_custom_theme(Some(&id), window, cx);
            let field = wb.custom_theme_ui.editor.as_ref().unwrap().inputs[1].clone();
            field.update(cx, |field, cx| field.set_value("#369", window, cx));
            wb.preview_custom_theme_edit(cx);
            let saved = wb.settings_ui.config.custom_themes.clone();
            wb.close_settings_modal(window, cx);
            assert!(wb.custom_theme_ui.editor.is_none());
            assert!(wb.custom_theme_ui.preview.is_none());
            assert_eq!(wb.settings_ui.config.custom_themes, saved);
            assert_eq!(cx.theme().background, original);

            wb.settings_ui.open = true;
            wb.edit_custom_theme(Some(&id), window, cx);
            let field = wb.custom_theme_ui.editor.as_ref().unwrap().inputs[1].clone();
            field.update(cx, |field, cx| field.set_value("#369", window, cx));
            wb.preview_custom_theme_edit(cx);
            wb.save_custom_theme(Some(CustomThemeAppearance::Light), false, window, cx);
            assert_eq!(wb.settings_ui.config.custom_themes.themes.len(), 1);
            assert_eq!(wb.settings_ui.config.custom_themes.light.as_deref(), Some(id.as_str()));
            assert_eq!(cx.theme().background, crate::ui::custom_theme::color("#336699ff").unwrap());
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
    std::fs::remove_dir_all(root).unwrap();
}
