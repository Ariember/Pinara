use super::*;

use gpui_kit::{EntityInputHandler as _, TestAppContext, VisualTestContext};

#[test]
fn typography_family_and_weight_changes_stay_with_the_selected_target() {
    let mut settings = AppSettings::default();
    let targets = [
        FontTarget::Interface,
        FontTarget::Editor,
        FontTarget::Terminal,
    ];
    for (target, family, weight) in [
        (FontTarget::Interface, "Interface 字体", 300),
        (FontTarget::Editor, "Editor 字体", 500),
        (FontTarget::Terminal, "Terminal 字体", 700),
    ] {
        let before = settings.clone();
        target.set_family(&mut settings, Some(family.into()));
        target.set_weight(&mut settings, weight);
        assert_eq!(target.family(&settings).as_deref(), Some(family));
        assert_eq!(target.weight(&settings), weight);
        for other in targets.into_iter().filter(|candidate| *candidate != target) {
            assert_eq!(other.family(&settings), other.family(&before));
            assert_eq!(other.weight(&settings), other.weight(&before));
        }
    }
    let before = settings.clone();
    FontTarget::Editor.set_family(&mut settings, None);
    assert_eq!(settings.editor_font_family, None);
    assert_eq!(settings.ui_font_family, before.ui_font_family);
    assert_eq!(settings.terminal_font_family, before.terminal_font_family);
}

#[test]
fn typography_picker_search_matches_current_target_and_handles_missing_fonts() {
    let installed = vec![
        SharedString::from("Consolas"),
        SharedString::from("等宽字体"),
    ];
    for target in [
        FontTarget::Interface,
        FontTarget::Editor,
        FontTarget::Terminal,
    ] {
        assert_eq!(
            target.choices(&installed, None, "  CONSO  "),
            vec![Some("Consolas".into())]
        );
        assert_eq!(
            target.choices(&installed, None, "等宽"),
            vec![Some("等宽字体".into())]
        );
        assert!(target.choices(&installed, None, "missing_xyz").is_empty());
        assert_eq!(target.choices(&[], None, ""), vec![None]);
        assert_eq!(
            target.choices(&[], None, target.default_label()),
            vec![None]
        );
        assert_eq!(
            target.choices(&installed, Some("Offline Mono"), "offline"),
            vec![Some("Offline Mono".into())]
        );
        assert_eq!(
            target.choices(&installed, Some("consolas"), "consolas"),
            vec![Some("Consolas".into())]
        );
        assert_eq!(
            target.choices(&["École Mono".into()], Some("école mono"), "ÉCOLE"),
            vec![Some("École Mono".into())]
        );
        let mut settings = AppSettings::default();
        target.set_family(&mut settings, Some("consolas".into()));
        let choices = target.choices(&installed, target.family(&settings).as_deref(), "");
        assert_eq!(target.selected_index(&choices, &settings), 1);
        assert_eq!(target.selected_index(&[], &settings), 0);
        target.set_family(&mut settings, None);
        assert_eq!(target.selected_index(&choices, &settings), 0);
    }
}

#[test]
fn typography_terminal_default_tracks_editor_without_changing_interface_font() {
    let settings = AppSettings {
        ui_font_family: Some("Interface Font".into()),
        editor_font_family: Some("Firmware Font".into()),
        ..AppSettings::default()
    };
    assert_eq!(
        FontTarget::Terminal.default_family(&settings).as_ref(),
        "Firmware Font"
    );
    assert_eq!(
        FontTarget::Editor.default_family(&settings),
        ui::resolved_editor_font_family(&AppSettings::default())
    );
    assert_eq!(settings.ui_font_family.as_deref(), Some("Interface Font"));
}

#[gpui_kit::test]
fn typography_picker_keyboard_search_empty_results_and_ime_are_safe(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        gpui_kit::base::set_reduce_motion_preference(
            gpui_kit::base::ReduceMotionPreference::Reduce,
            cx,
        );
        ui::init_theme(gpui_kit::component::ThemeMode::Light, cx);
    });
    let root = std::env::temp_dir().join(format!(
        "pinara_font_picker_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    ));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("settings.toml"),
        "schema_version = 1\nterminal_enabled = false\ngit_enabled = false\nlsp_module_enabled = false\nembedded_module_enabled = false\n").unwrap();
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
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(workbench.read_with(vcx, |wb, _| wb.settings_ui.config_loaded));
    let open_picker = |target: FontTarget, page: SettingsPage, vcx: &mut VisualTestContext| {
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.settings_ui.open = true;
                wb.settings_ui.active_page = page;
                wb.settings_ui.config.terminal_enabled = true;
                wb.settings_ui.available_fonts = vec!["Cascadia Code".into(), "Consolas".into()];
                wb.settings_ui.clear_font_search(window, cx);
                wb.settings_ui.font_picker_target = target;
                wb.settings_ui.font_picker_open = true;
                wb.settings_ui
                    .font_search_input
                    .read(cx)
                    .focus_handle(cx)
                    .focus(window, cx);
                cx.notify();
            });
            window.refresh();
            window.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        VisualTestContext::update(vcx, |window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    };
    open_picker(FontTarget::Editor, SettingsPage::Editor, vcx);
    vcx.simulate_input("CONSO");
    vcx.simulate_keystrokes("enter");
    workbench.read_with(vcx, |wb, _| {
        assert_eq!(
            wb.settings_ui.config.editor_font_family.as_deref(),
            Some("Consolas")
        );
        assert_eq!(wb.settings_ui.config.ui_font_family, None);
        assert_eq!(wb.settings_ui.config.terminal_font_family, None);
        assert!(!wb.settings_ui.font_picker_open);
    });

    open_picker(FontTarget::Terminal, SettingsPage::Terminal, vcx);
    vcx.simulate_input("missing_font_xyz");
    vcx.simulate_keystrokes("down enter");
    workbench.read_with(vcx, |wb, _| {
        assert_eq!(wb.settings_ui.config.terminal_font_family, None);
        assert!(wb.settings_ui.font_picker_open);
    });
    vcx.simulate_keystrokes("escape");
    assert!(!workbench.read_with(vcx, |wb, _| wb.settings_ui.font_picker_open));

    open_picker(FontTarget::Interface, SettingsPage::Appearance, vcx);
    vcx.simulate_keystrokes("down down enter");
    workbench.read_with(vcx, |wb, _| {
        assert_eq!(
            wb.settings_ui.config.ui_font_family.as_deref(),
            Some("Consolas")
        );
        assert_eq!(
            wb.settings_ui.config.editor_font_family.as_deref(),
            Some("Consolas")
        );
        assert_eq!(wb.settings_ui.config.terminal_font_family, None);
    });
    open_picker(FontTarget::Interface, SettingsPage::Appearance, vcx);
    VisualTestContext::update(vcx, |window, cx| {
        let input = workbench.read(cx).settings_ui.font_search_input.clone();
        input.update(cx, |input, cx| {
            input.replace_and_mark_text_in_range(None, "Cascadia", None, window, cx);
            assert!(input.is_composing());
        });
    });
    vcx.simulate_keystrokes("enter");
    assert_eq!(
        workbench.read_with(vcx, |wb, _| wb.settings_ui.config.ui_font_family.clone()),
        Some("Consolas".into())
    );
    for _ in 0..400 {
        vcx.run_until_parked();
        if !workbench.read_with(vcx, |wb, _| wb.settings_ui.saving) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let _ = std::fs::remove_dir_all(root);
}
