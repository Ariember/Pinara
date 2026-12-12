use super::*;
use pinara_core::settings::{ColorScheme, WhitespaceMode};

fn editor_window<'a>(
    cx: &'a mut TestAppContext,
    dir: &Path,
    file: Option<PathBuf>,
) -> (Entity<PinaraWorkbench>, &'a mut VisualTestContext) {
    cx.background_executor.allow_parking();
    let cfg = test_config(dir);
    let config = cfg.config_dir.as_ref().unwrap();
    std::fs::create_dir_all(config).unwrap();
    std::fs::write(
        config.join("settings.toml"),
        "show_bottom_panel_on_startup = false\nauto_save = \"after_delay\"\ndefault_new_file_language = \"rust\"\n",
    ).unwrap();
    let expected = usize::from(file.is_some());
    let (workbench, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        ui::init_theme(gpui_kit::component::ThemeMode::Light, cx);
        bind_shortcuts(cx);
        PinaraWorkbench::new_with_config(
            EngineRuntime::new().unwrap(),
            None,
            file,
            WorkbenchConfig {
                auto_probe_tools_on_startup: false,
                ..cfg
            },
            window,
            cx,
        )
    });
    pump_until(vcx, 200, |vcx| {
        workbench.read_with(vcx, |wb, _| {
            wb.settings_ui.config_loaded && wb.open_tab_count() == expected
        })
    });
    (workbench, vcx)
}

fn edit(workbench: &Entity<PinaraWorkbench>, vcx: &mut VisualTestContext, text: &str) {
    vcx.update(|window, cx| {
        workbench
            .read(cx)
            .editor_adapter()
            .entity()
            .clone()
            .update(cx, |state, cx| {
                state.replace_text_in_range(None, text, window, cx);
            });
    });
    vcx.run_until_parked();
}

#[gpui_kit::test]
fn build_flash_success_notice_restarts_and_respects_settings(cx: &mut TestAppContext) {
    let dir = unique_test_dir("success-notice");
    let (workbench, vcx) = editor_window(cx, &dir, None);
    vcx.update(|window, cx| {
        workbench.update(cx, |wb, cx| wb.show_success_notice("first".into(), cx));
        window.render_frame(cx);
        let notice = window.find("build-flash-success");
        assert_eq!(notice.label(), Some("first"));
        assert!(notice.visible());
        let viewport = window.viewport_size();
        assert!(notice.bounds().center().x > viewport.width / 2.);
        assert!(notice.bounds().center().y > viewport.height / 2.);
    });
    vcx.executor().advance_clock(Duration::from_secs(1));
    workbench.update(vcx, |wb, cx| wb.show_success_notice("second".into(), cx));
    vcx.executor().advance_clock(Duration::from_millis(1999));
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("build-flash-success").label(), Some("second"));
    });
    vcx.executor().advance_clock(Duration::from_millis(1));
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        workbench.update(cx, |wb, cx| {
            assert!(wb.success_notice.is_none());
            wb.show_success_notice("third".into(), cx);
            wb.update_app_settings(|s| s.show_build_flash_success = false, window, cx);
            assert!(wb.success_notice.is_none());
            wb.show_success_notice("disabled".into(), cx);
            assert!(wb.success_notice.is_none());
        });
    });
    pump_until(vcx, 200, |vcx| {
        workbench.read_with(vcx, |wb, _| !wb.settings_ui.saving)
    });
    let saved = std::fs::read_to_string(dir.join("config/settings.toml")).unwrap();
    assert!(saved.contains("show_build_flash_success = false"));
}

#[gpui_kit::test]
fn delayed_save_waits_for_the_last_edit_and_preserves_crlf(cx: &mut TestAppContext) {
    let (dir, path) = unique_test_c_file("delayed-save");
    let original = std::fs::read(&path).unwrap();
    let (workbench, vcx) = editor_window(cx, &dir, Some(path.clone()));
    workbench.read_with(vcx, |wb, _| {
        assert_eq!(wb.settings_ui.config.auto_save, AutoSaveMode::AfterDelay)
    });
    edit(&workbench, vcx, "// 第一行\n");
    vcx.executor().advance_clock(Duration::from_millis(750));
    edit(&workbench, vcx, "// 第二行\n");
    vcx.executor().advance_clock(Duration::from_millis(500));
    vcx.run_until_parked();
    workbench.read_with(vcx, |wb, _| {
        let tab = wb.active_tab().unwrap();
        assert!(tab.meta.is_dirty() && !tab.is_saving);
    });
    assert_eq!(std::fs::read(&path).unwrap(), original);
    vcx.executor().advance_clock(Duration::from_millis(550));
    pump_until(vcx, 200, |vcx| {
        workbench.read_with(vcx, |wb, _| !wb.tab_strip.has_dirty_tabs())
    });
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("// 第一行\r\n// 第二行\r\n"));
    assert!(saved.as_bytes().ends_with(&original));
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn native_input_stays_out_of_the_editor_while_a_picker_is_open(cx: &mut TestAppContext) {
    let dir = unique_test_dir("modal-native-input");
    let (workbench, vcx) = editor_window(cx, &dir, None);
    vcx.simulate_keystrokes("ctrl-n");
    edit(&workbench, vcx, "int adc;\n");
    vcx.update(|_, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string("gpio".into()));
        workbench
            .read(cx)
            .editor_adapter()
            .entity()
            .clone()
            .update(cx, |state, cx| {
                state.set_selected_range(4..7, cx);
            });
    });

    vcx.simulate_keystrokes("ctrl-k b");
    vcx.update(|window, cx| window.draw(cx).clear(cx));
    vcx.simulate_keystrokes("x ctrl-v");
    workbench.read_with(vcx, |wb, cx| {
        assert!(wb.editor_context.bookmarks_modal_open);
        assert_eq!(wb.editor_adapter().snapshot_text(cx), "int adc;\n");
        assert_eq!(wb.editor_adapter().entity().read(cx).selected_range(), 4..7);
    });
    vcx.simulate_keystrokes("escape");
    vcx.update(|window, cx| window.draw(cx).clear(cx));
    vcx.simulate_keystrokes("ctrl-v");
    workbench.read_with(vcx, |wb, cx| {
        assert!(!wb.editor_context.bookmarks_modal_open);
        assert_eq!(wb.editor_adapter().snapshot_text(cx), "int gpio;\n");
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn settings_input_does_not_send_commands_to_the_covered_document(cx: &mut TestAppContext) {
    let dir = unique_test_dir("settings-command-focus");
    let (workbench, vcx) = editor_window(cx, &dir, None);
    vcx.simulate_keystrokes("ctrl-n");
    edit(&workbench, vcx, "int adc;\n");
    vcx.update(|window, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string("gpio".into()));
        workbench.update(cx, |wb, cx| {
            wb.editor_adapter()
                .entity()
                .update(cx, |state, cx| state.set_selected_range(4..7, cx));
            wb.open_settings_modal(Some(SettingsPage::General), window, cx);
        });
        window.draw(cx).clear(cx);
    });
    vcx.simulate_keystrokes("ctrl-v ctrl-shift-alt-v ctrl-g ctrl-n f1 ctrl-f2");
    workbench.read_with(vcx, |wb, cx| {
        assert!(wb.settings_ui.open);
        assert_eq!(
            wb.settings_ui.search_input.read(cx).value().as_ref(),
            "gpio"
        );
        assert!(!wb.is_quick_open() && !wb.editor_bars.goto_open);
        assert_eq!(wb.tabs.len(), 1);
        assert!(wb.editor_context.bookmarks.is_empty());
        assert_eq!(wb.editor_adapter().snapshot_text(cx), "int adc;\n");
        assert_eq!(wb.editor_adapter().entity().read(cx).selected_range(), 4..7);
    });
    vcx.simulate_keystrokes("ctrl-k ctrl-t");
    workbench.read_with(vcx, |wb, _| {
        assert_eq!(wb.settings_ui.active_page, SettingsPage::Appearance);
    });
    vcx.simulate_keystrokes("ctrl-k ctrl-s");
    workbench.read_with(vcx, |wb, _| {
        assert_eq!(wb.settings_ui.active_page, SettingsPage::Shortcuts);
    });
    vcx.simulate_keystrokes("ctrl-,");
    vcx.update(|window, cx| window.draw(cx).clear(cx));
    vcx.simulate_keystrokes("ctrl-shift-alt-v");
    workbench.read_with(vcx, |wb, cx| {
        assert!(!wb.settings_ui.open);
        assert_eq!(wb.editor_adapter().snapshot_text(cx), "int gpio;\n");
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn locking_all_tabs_keeps_disk_protection_and_rejects_an_active_composition(
    cx: &mut TestAppContext,
) {
    let dir = unique_test_dir("editor-locks");
    let (workbench, vcx) = editor_window(cx, &dir, None);
    vcx.update(|window, cx| {
        workbench.update(cx, |wb, cx| {
            let disk = wb.new_untitled_tab(window, cx);
            wb.tabs.get_mut(&disk).unwrap().meta.disk_metadata.read_only = true;
            wb.new_untitled_tab(window, cx);
            wb.toggle_active_tab_readonly(cx);
            let active = wb.new_untitled_tab(window, cx);
            let toggle = commands::Command::ToggleAllReadOnly;
            toggle.run(wb, window, cx);
            assert!(wb.tabs.values().all(OpenTab::is_readonly));
            toggle.run(wb, window, cx);
            assert!(wb.tabs[&disk].is_readonly());
            assert!(wb.tabs.values().all(|tab| !tab.editor.is_manual_readonly()));
            wb.tabs[&active].editor.entity().update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "pin", None, window, cx)
            });
            toggle.run(wb, window, cx);
            assert!(wb.tabs[&active].editor.is_composing(cx));
            assert!(wb.tabs.values().all(|tab| !tab.editor.is_manual_readonly()));
        })
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn manual_save_does_not_normalize_a_locked_editor(cx: &mut TestAppContext) {
    let (dir, path) = unique_test_c_file("locked-editor-save");
    std::fs::write(&path, "int adc;  ").unwrap();
    let (workbench, vcx) = editor_window(cx, &dir, Some(path.clone()));
    edit(&workbench, vcx, "static ");
    vcx.update(|window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.settings_ui.config.trim_trailing_whitespace = true;
            wb.settings_ui.config.insert_final_newline = true;
            wb.toggle_active_tab_readonly(cx);
            wb.save_current(window, cx);
        })
    });
    pump_until(vcx, 200, |vcx| {
        workbench.read_with(vcx, |wb, _| !wb.tab_strip.has_dirty_tabs())
    });
    let saved = std::fs::read_to_string(&path).unwrap();
    assert_eq!(saved, "static int adc;  ");
    workbench.read_with(vcx, |wb, cx| {
        assert_eq!(wb.editor_adapter().snapshot_text(cx), saved);
        assert!(wb.editor_adapter().is_manual_readonly());
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn autosave_respects_read_only_cancel_and_external_edits(cx: &mut TestAppContext) {
    let (dir, path) = unique_test_c_file("delayed-guard");
    let original = std::fs::read(&path).unwrap();
    let (workbench, vcx) = editor_window(cx, &dir, Some(path.clone()));
    edit(&workbench, vcx, "// draft\n");
    workbench.update(vcx, |wb, cx| wb.toggle_active_tab_readonly(cx));
    vcx.executor().advance_clock(Duration::from_secs(2));
    vcx.run_until_parked();
    assert_eq!(std::fs::read(&path).unwrap(), original);
    vcx.update(|window, cx| {
        workbench.update(cx, |wb, cx| {
            assert!(wb.active_tab().unwrap().meta.is_dirty());
            wb.toggle_active_tab_readonly(cx);
            wb.update_app_settings(|s| s.auto_save = AutoSaveMode::Off, window, cx);
            assert!(wb.active_tab().unwrap().delayed_save.is_none());
        })
    });
    edit(&workbench, vcx, "// still editing\n");
    vcx.executor().advance_clock(Duration::from_secs(2));
    vcx.run_until_parked();
    assert_eq!(std::fs::read(&path).unwrap(), original);
    workbench.update(vcx, |wb, _| {
        wb.settings_ui.config.auto_save = AutoSaveMode::AfterDelay
    });
    edit(&workbench, vcx, "// latest\n");
    std::fs::write(&path, "int external_change;\r\n").unwrap();
    vcx.executor().advance_clock(Duration::from_secs(2));
    pump_until(vcx, 200, |vcx| {
        workbench.read_with(vcx, |wb, _| {
            let tab = wb.active_tab().unwrap();
            !tab.is_saving
                && (tab.meta.external_change_kind.is_active() || wb.document_banner.is_some())
        })
    });
    workbench.read_with(vcx, |wb, cx| {
        assert!(wb.active_tab().unwrap().meta.is_dirty());
        assert!(wb.editor_adapter().snapshot_text(cx).contains("// latest"));
    });
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "int external_change;\r\n"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn live_preferences_preserve_local_indent_content_and_undo(cx: &mut TestAppContext) {
    let dir = unique_test_dir("live-preferences");
    let (workbench, vcx) = editor_window(cx, &dir, None);
    vcx.update(|window, cx| {
        workbench.update(cx, |wb, cx| {
            let id = wb.new_untitled_tab(window, cx);
            assert_eq!(wb.editor_adapter().language_id(), "rust");
            assert!(wb.editor_adapter().is_language_auto());
            wb.set_tab_indentation(id, 2, false, cx);
        })
    });
    edit(&workbench, vcx, "fn 启动() {\n\t// init\n}\n");
    let version = workbench.read_with(vcx, |wb, _| wb.active_tab().unwrap().meta.version);
    vcx.update(|window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.update_app_settings(
                |s| {
                    s.theme = AppThemePreference::Dark;
                    s.dark_scheme = ColorScheme::Jade;
                    s.ui_zoom_percent = 125;
                    s.editor_font_size = 16;
                    s.editor_rulers = vec![100, 72, 72];
                    s.minimap = true;
                    s.render_line_endings = true;
                    s.render_whitespace = true;
                    s.whitespace_mode = WhitespaceMode::Leading;
                    s.word_wrap = true;
                },
                window,
                cx,
            );
        });
        window.draw(cx).clear(cx);
    });
    vcx.executor().advance_clock(Duration::from_secs(2));
    pump_until(vcx, 200, |vcx| {
        workbench.read_with(vcx, |wb, _| !wb.settings_ui.saving)
    });
    workbench.read_with(vcx, |wb, cx| {
        assert!(cx.theme().is_dark());
        assert_eq!(cx.theme().mono_font_size, px(20.));
        assert_eq!(wb.settings_ui.config.editor_rulers, [72, 100]);
        assert_eq!(wb.editor_adapter().tab_width(), 2);
        assert!(!wb.editor_adapter().insert_spaces());
        assert_eq!(
            wb.editor_adapter().snapshot_text(cx),
            "fn 启动() {\n\t// init\n}\n"
        );
        assert_eq!(wb.active_tab().unwrap().meta.version, version);
        assert!(wb.active_tab().unwrap().delayed_save.is_none());
        assert!(wb.active_tab().unwrap().meta.is_dirty());
        assert!(wb.pending_close.is_none());
    });
    vcx.simulate_keystrokes("ctrl-z");
    workbench.read_with(vcx, |wb, cx| {
        assert_eq!(wb.editor_adapter().snapshot_text(cx), "")
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn editor_shortcuts_follow_input_focus_and_restore_after_palette(cx: &mut TestAppContext) {
    let dir = unique_test_dir("editor-keymap");
    let (workbench, vcx) = editor_window(cx, &dir, None);
    vcx.update(|window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.new_untitled_tab(window, cx);
        })
    });
    edit(&workbench, vcx, "let n = 42;");
    vcx.simulate_keystrokes("alt-shift-down");
    workbench.read_with(vcx, |wb, cx| {
        assert_eq!(
            wb.editor_adapter().snapshot_text(cx),
            "let n = 42;\nlet n = 42;"
        )
    });
    vcx.simulate_keystrokes("ctrl-z ctrl-shift-p");
    workbench.read_with(vcx, |wb, _| assert!(wb.is_quick_open()));
    vcx.simulate_keystrokes("alt-shift-down escape");
    workbench.read_with(vcx, |wb, cx| {
        assert!(!wb.is_quick_open());
        assert_eq!(wb.editor_adapter().snapshot_text(cx), "let n = 42;");
    });
    vcx.simulate_keystrokes("ctrl-f2");
    workbench.read_with(vcx, |wb, _| {
        assert_eq!(wb.editor_context.bookmarks.len(), 1)
    });
    vcx.simulate_keystrokes("ctrl-f2");
    workbench.read_with(vcx, |wb, _| assert!(wb.editor_context.bookmarks.is_empty()));
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(debug_assertions)]
#[gpui_kit::test]
fn clicking_assigned_and_unassigned_shortcuts_starts_recording(cx: &mut TestAppContext) {
    let dir = unique_test_dir("shortcut-click");
    let (workbench, vcx) = editor_window(cx, &dir, None);
    for cmd in [
        commands::Command::ToggleBookmark,
        commands::Command::ClearBookmarks,
    ] {
        vcx.update(|window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.open_settings_modal(Some(SettingsPage::Shortcuts), window, cx);
                wb.settings_ui.keys_query = cmd.label().to_owned();
            });
            window.draw(cx).clear(cx);
        });
        let key = vcx.debug_bounds(cmd.id()).expect("shortcut button");
        vcx.simulate_click(key.center(), Default::default());
        vcx.run_until_parked();
        workbench.read_with(vcx, |wb, _| assert!(wb.settings_ui.recording.is_some()));
        vcx.simulate_keystrokes("escape");
        workbench.read_with(vcx, |wb, _| assert!(wb.settings_ui.recording.is_none()));
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn recording_keeps_editor_safe_blocks_conflicts_and_round_trips(cx: &mut TestAppContext) {
    let dir = unique_test_dir("editor-shortcut-config");
    let (workbench, vcx) = editor_window(cx, &dir, None);
    let cmd = commands::Command::ToggleBookmark;
    vcx.update(|window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.new_untitled_tab(window, cx);
        })
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_settings_modal(Some(SettingsPage::Shortcuts), window, cx);
            wb.record_shortcut(cmd.id(), cmd.label(), window, cx);
            assert!(commands::check_shortcut(cmd.id(), "ctrl-shift-b", cx).is_err());
            assert!(commands::check_shortcut(cmd.id(), "a", cx).is_err());
            assert!(commands::check_shortcut(cmd.id(), "ctrl-k ctrl-f", cx).is_err());
            assert!(commands::check_shortcut(cmd.id(), "ctrl-space", cx).is_err());
            for value in [
                "ctrl-space ctrl-a",
                "alt-f4 ctrl-x",
                "ctrl-foo",
                "ctrl-f25",
                "  ",
            ] {
                assert!(
                    commands::check_shortcut(cmd.id(), value, cx).is_err(),
                    "{value}"
                );
            }
            assert!(commands::check_shortcut(cmd.id(), "", cx).is_ok());
        });
        window.draw(cx).clear(cx);
    });
    // A conflicting key must be captured without executing either command.
    vcx.simulate_keystrokes("ctrl-n");
    vcx.update(|window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.apply_shortcut(window, cx);
            assert!(wb.settings_ui.config.keybindings.is_empty());
            assert_eq!(wb.tabs.len(), 1);
            assert!(wb.settings_ui.recording.is_some());
        })
    });
    vcx.simulate_keystrokes("ctrl-k ctrl-q");
    vcx.update(|window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.apply_shortcut(window, cx);
            assert_eq!(cmd.effective_key(cx), Some("ctrl-k ctrl-q"));
            wb.close_settings_modal(window, cx);
        })
    });
    pump_until(vcx, 200, |vcx| {
        workbench.read_with(vcx, |wb, _| !wb.settings_ui.saving)
    });
    vcx.simulate_keystrokes("ctrl-f2");
    workbench.read_with(vcx, |wb, _| assert!(wb.editor_context.bookmarks.is_empty()));
    vcx.simulate_keystrokes("ctrl-k ctrl-q");
    workbench.read_with(vcx, |wb, _| {
        assert_eq!(wb.editor_context.bookmarks.len(), 1)
    });
    let store = pinara_engine::persistence::AppSettingsStore::new(dir.join("config"));
    let settings = EngineRuntime::new()
        .unwrap()
        .handle()
        .block_on(store.load())
        .unwrap()
        .settings;
    assert_eq!(
        settings.keybindings.get(cmd.id()).map(String::as_str),
        Some("ctrl-k ctrl-q")
    );
    vcx.update(|window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.update_app_settings(|s| s.keybindings.clear(), window, cx);
            assert_eq!(cmd.effective_key(cx), Some("ctrl-f2"));
        })
    });
    vcx.simulate_keystrokes("ctrl-f2");
    pump_until(vcx, 200, |vcx| {
        workbench.read_with(vcx, |wb, _| !wb.settings_ui.saving)
    });
    workbench.read_with(vcx, |wb, _| assert!(wb.editor_context.bookmarks.is_empty()));
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn paste_detects_only_automatic_untitled_buffers_and_keeps_native_undo(cx: &mut TestAppContext) {
    let dir = unique_test_dir("paste-detection");
    let (workbench, vcx) = editor_window(cx, &dir, None);
    let json = r#"{"芯片":"STM32","clock":72000000}"#;
    vcx.update(|window, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(json.into()));
        workbench.update(cx, |wb, cx| {
            wb.settings_ui.config.detect_language_on_paste = true;
            wb.new_untitled_tab(window, cx);
            assert_eq!(wb.editor_adapter().language_id(), "rust");
        });
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("ctrl-v");
    workbench.read_with(vcx, |wb, cx| {
        assert_eq!(wb.editor_adapter().snapshot_text(cx), json);
        assert_eq!(wb.editor_adapter().language_id(), "json");
        assert!(wb.editor_adapter().is_language_auto());
    });
    vcx.simulate_keystrokes("ctrl-z");
    workbench.read_with(vcx, |wb, cx| {
        assert_eq!(wb.editor_adapter().snapshot_text(cx), "")
    });
    vcx.update(|window, cx| {
        workbench.update(cx, |wb, cx| {
            let id = wb.new_untitled_tab(window, cx);
            wb.set_tab_language(id, "cpp", cx);
        })
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("ctrl-v");
    workbench.read_with(vcx, |wb, cx| {
        assert_eq!(wb.editor_adapter().snapshot_text(cx), json);
        assert_eq!(wb.editor_adapter().language_id(), "cpp");
        assert!(!wb.editor_adapter().is_language_auto());
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn comparison_and_bookmark_commands_leave_the_active_buffer_untouched(cx: &mut TestAppContext) {
    let dir = unique_test_dir("editor-menu");
    let (workbench, vcx) = editor_window(cx, &dir, None);
    let text = "one\n二 😺\nthree\nfour";
    vcx.update(|window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.new_untitled_tab(window, cx);
        })
    });
    edit(&workbench, vcx, text);
    let before = workbench.read_with(vcx, |wb, _| wb.active_tab().unwrap().meta.version);
    vcx.update(|window, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string("other\r\nversion".into()));
        workbench.update(cx, |wb, cx| {
            for line in [4, 2] {
                wb.jump_active_editor_to_line(line, None, ColumnUnit::Char, window, cx);
                commands::Command::ToggleBookmark.run(wb, window, cx);
            }
            for (cmd, line) in [
                (commands::Command::NextBookmark, 4),
                (commands::Command::NextBookmark, 2),
                (commands::Command::PreviousBookmark, 4),
            ] {
                cmd.run(wb, window, cx);
                assert_eq!(wb.editor_adapter().cursor_position(cx).line + 1, line);
            }
            commands::Command::CompareClipboard.run(wb, window, cx);
            let snapshot = wb.active_tab().unwrap().disk_snapshot.as_ref().unwrap();
            assert_eq!(snapshot.snapshot_text(cx), "other\nversion");
            assert_eq!(snapshot.language_id(), "rust");
        });
        window.draw(cx).clear(cx);
        workbench.update(cx, |wb, cx| {
            commands::Command::CloseComparison.run(wb, window, cx);
            let tab = wb.active_tab().unwrap();
            assert!(tab.disk_snapshot.is_none());
            assert_eq!(tab.meta.version, before);
            assert_eq!(tab.editor.snapshot_text(cx), text);
        });
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn wheel_zoom_only_handles_control_in_the_code_area(cx: &mut TestAppContext) {
    use gpui_kit::{Modifiers, ScrollDelta, point};
    let dir = unique_test_dir("wheel-zoom");
    let (workbench, vcx) = editor_window(cx, &dir, None);
    let id = vcx.update(|window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.settings_ui.config.wheel_zoom = true;
            wb.new_untitled_tab(window, cx)
        })
    });
    edit(&workbench, vcx, &"void task(void);\n".repeat(500));
    let start = workbench.read_with(vcx, |wb, _| wb.settings_ui.config.editor_font_size);
    let wheel = |vcx: &mut VisualTestContext, control: bool, delta: f32| {
        vcx.simulate_modifiers_change(Modifiers {
            control,
            ..Default::default()
        });
        vcx.update(|window, cx| {
            window.scroll(
                ("editor-live-context-host", id.0),
                ScrollDelta::Lines(point(0.0, delta)),
                cx,
            )
        });
        vcx.run_until_parked();
        workbench.read_with(vcx, |wb, _| wb.settings_ui.config.editor_font_size)
    };
    assert_eq!(wheel(vcx, false, 3.), start);
    assert_eq!(wheel(vcx, true, 3.), start + 1);
    assert_eq!(wheel(vcx, true, -3.), start);
    workbench.update(vcx, |wb, _| wb.settings_ui.config.wheel_zoom = false);
    assert_eq!(wheel(vcx, true, 3.), start);
    vcx.simulate_modifiers_change(Modifiers::default());
    pump_until(vcx, 200, |vcx| {
        workbench.read_with(vcx, |wb, _| !wb.settings_ui.saving)
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn welcome_shortcuts_work_before_focus_and_editor_symbols_override_folder(cx: &mut TestAppContext) {
    let dir = unique_test_dir("welcome-keys");
    let (workbench, vcx) = editor_window(cx, &dir, None);
    vcx.update(|window, cx| window.render_frame(cx));
    vcx.simulate_keystrokes("ctrl-n");
    vcx.run_until_parked();
    workbench.read_with(vcx, |wb, _| assert_eq!(wb.open_tab_count(), 1));
    edit(&workbench, vcx, "fn init() {}\nfn run() {}");
    vcx.simulate_keystrokes("ctrl-shift-o");
    workbench.read_with(vcx, |wb, _| assert!(wb.is_quick_open()));
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    vcx.simulate_keystrokes("ctrl-k m");
    workbench.read_with(vcx, |wb, _| assert!(wb.is_quick_open()));
    vcx.simulate_keystrokes("escape");
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn bindings_are_unique_and_bad_config_does_not_override_typing(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        bind_shortcuts(cx);
        let mut ids = HashSet::new();
        let mut shortcuts = HashSet::new();
        for cmd in commands::Command::all() {
            assert!(ids.insert(cmd.id()), "duplicate ID {cmd:?}");
            assert!(!cmd.label().trim().is_empty());
            if let Some(key) = cmd.key() {
                assert!(shortcuts.insert(key), "duplicate shortcut {key} on {cmd:?}");
            }
        }
        let count = cx.key_bindings().borrow().bindings().len();
        let cmd = commands::Command::Palette;
        let broken = [(cmd.id().to_string(), "s".to_owned())].into();
        commands::install(&broken, cx);
        assert!(commands::invalid_shortcuts(cx));
        assert_eq!(cmd.effective_key(cx), cmd.key());
        commands::install(&Default::default(), cx);
        assert_eq!(cx.key_bindings().borrow().bindings().len(), count);
    });
}
