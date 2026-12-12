use std::path::PathBuf;

use gpui_kit::component::ThemeMode;
use gpui_kit::{
    AppContext as _, Entity, EntityInputHandler as _, Task, TestAppContext, VisualTestContext,
};
use pinara_core::{DEFAULT_TERMINAL_SCROLLBACK_LINES, ShellChoice, TerminalScreen, TerminalSize};
use pinara_engine::EngineRuntime;

use crate::app::tests::{pump_until, unique_test_dir};
use crate::app::{PinaraWorkbench, bind_shortcuts};
use crate::panels::terminal::{TerminalSurfaceView, TerminalTab};
use crate::workbench::WorkbenchConfig;

fn workbench(
    cx: &mut TestAppContext,
) -> (Entity<PinaraWorkbench>, &mut VisualTestContext, PathBuf) {
    cx.background_executor.allow_parking();
    let dir = unique_test_dir("vim-keys");
    std::fs::write(
        dir.join("settings.toml"),
        "terminal_enabled = false\nshow_bottom_panel_on_startup = false\nvim_mode = false\n",
    )
    .unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::init_theme(ThemeMode::Light, cx);
        gpui_kit::base::set_reduce_motion_preference(
            gpui_kit::base::ReduceMotionPreference::Reduce,
            cx,
        );
        bind_shortcuts(cx);
    });
    let mut slot = None;
    let (_, vcx) = cx.add_window_view(|window, cx| {
        let wb = cx.new(|cx| {
            PinaraWorkbench::new_with_config(
                EngineRuntime::new().unwrap(),
                None,
                None,
                WorkbenchConfig {
                    config_dir: Some(dir.clone()),
                    artifact_cache_dir: Some(dir.join("artifacts")),
                    auto_probe_tools_on_startup: false,
                    ..WorkbenchConfig::default()
                },
                window,
                cx,
            )
        });
        slot = Some(wb.clone());
        gpui_kit::base::Root::new(wb, window, cx)
    });
    let wb = slot.unwrap();
    pump_until(vcx, 200, |vcx| {
        wb.read_with(vcx, |wb, _| wb.settings_ui.config_loaded)
    });
    vcx.update(|window, cx| {
        wb.update(cx, |wb, cx| {
            assert!(wb.vim.subscription.is_none());
            wb.new_untitled_tab(window, cx);
            wb.editor_adapter().entity().update(cx, |state, cx| {
                state.replace_text_in_range(None, "alpha beta\nnext", window, cx);
                state.set_selected_range(0..0, cx);
            });
            wb.update_app_settings(|cfg| cfg.vim_mode = true, window, cx);
        });
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
    wb.read_with(vcx, |wb, _| assert!(wb.vim.subscription.is_some()));
    (wb, vcx, dir)
}

fn source(wb: &Entity<PinaraWorkbench>, vcx: &VisualTestContext) -> String {
    wb.read_with(vcx, |wb, cx| wb.editor_adapter().snapshot_text(cx))
}

#[gpui_kit::test]
fn workbench_clipboard_setting_switches_without_reinstalling_vim(cx: &mut TestAppContext) {
    use gpui_kit::ClipboardItem;
    use pinara_core::VimClipboard;

    let (wb, vcx, dir) = workbench(cx);
    vcx.write_to_clipboard(ClipboardItem::new_string("outside".into()));
    vcx.simulate_keystrokes("y l");
    assert_eq!(
        vcx.read_from_clipboard().unwrap().text().as_deref(),
        Some("outside")
    );
    vcx.update(|window, cx| {
        wb.update(cx, |wb, cx| {
            wb.update_app_settings(|cfg| cfg.vim_clipboard = VimClipboard::Yank, window, cx);
        })
    });
    vcx.simulate_keystrokes("y w");
    assert_eq!(
        vcx.read_from_clipboard().unwrap().text().as_deref(),
        Some("alpha ")
    );
    vcx.update(|window, cx| {
        wb.update(cx, |wb, cx| {
            wb.update_app_settings(|cfg| cfg.vim_clipboard = VimClipboard::Always, window, cx);
        })
    });
    vcx.write_to_clipboard(ClipboardItem::new_string("中".into()));
    vcx.simulate_keystrokes("shift-p");
    assert_eq!(source(&wb, vcx), "中alpha beta\nnext");
    vcx.simulate_keystrokes("u");
    vcx.update(|window, cx| {
        wb.update(cx, |wb, cx| {
            wb.update_app_settings(|cfg| cfg.vim_clipboard = VimClipboard::Explicit, window, cx);
        })
    });
    vcx.simulate_keystrokes("0 p");
    assert_eq!(source(&wb, vcx), "aalpha lpha beta\nnext");
    assert_eq!(
        vcx.read_from_clipboard().unwrap().text().as_deref(),
        Some("中")
    );
    finish(wb, vcx, dir);
}

fn finish(wb: Entity<PinaraWorkbench>, vcx: &mut VisualTestContext, dir: PathBuf) {
    pump_until(vcx, 200, |vcx| {
        wb.read_with(vcx, |wb, _| !wb.settings_ui.saving)
    });
    vcx.update(|window, cx| wb.update(cx, |wb, cx| wb.finalize_window_close(window, cx)));
    drop(wb);
    vcx.run_until_parked();
    std::fs::remove_dir_all(dir).unwrap();
}

#[gpui_kit::test]
fn workbench_readonly_insert_escape_and_live_vim_toggle(cx: &mut TestAppContext) {
    let (wb, vcx, dir) = workbench(cx);
    wb.update(vcx, |wb, cx| wb.toggle_active_tab_readonly(cx));
    vcx.run_until_parked();
    vcx.simulate_keystrokes("i a shift-i shift-a o shift-o x d d c w p u ctrl-r escape");
    assert_eq!(source(&wb, vcx), "alpha beta\nnext");
    wb.read_with(vcx, |wb, cx| {
        assert!(wb.editor_adapter().is_manual_readonly());
        assert!(!wb.editor_adapter().entity().read(cx).is_editable());
        assert_eq!(wb.vim.session.mode, super::Mode::Normal);
    });
    wb.update(vcx, |wb, cx| wb.toggle_active_tab_readonly(cx));
    vcx.simulate_keystrokes("0 i z escape");
    assert_eq!(source(&wb, vcx), "zalpha beta\nnext");
    vcx.simulate_keystrokes("u");
    assert_eq!(source(&wb, vcx), "alpha beta\nnext");
    vcx.simulate_keystrokes("i");
    wb.update(vcx, |wb, cx| wb.toggle_active_tab_readonly(cx));
    vcx.simulate_keystrokes("x y z escape");
    assert_eq!(source(&wb, vcx), "alpha beta\nnext");
    vcx.update(|window, cx| {
        wb.update(cx, |wb, cx| {
            wb.update_app_settings(|cfg| cfg.vim_mode = false, window, cx);
            assert!(wb.vim.subscription.is_none());
        })
    });
    vcx.simulate_keystrokes("i x");
    assert_eq!(source(&wb, vcx), "alpha beta\nnext");
    vcx.update(|window, cx| {
        wb.update(cx, |wb, cx| {
            wb.toggle_active_tab_readonly(cx);
            wb.update_app_settings(|cfg| cfg.vim_mode = true, window, cx);
        })
    });
    vcx.simulate_keystrokes("h j k l escape");
    assert_eq!(source(&wb, vcx), "alpha beta\nnext");
    vcx.update(|window, cx| {
        wb.update(cx, |wb, cx| {
            wb.update_app_settings(|cfg| cfg.vim_mode = false, window, cx);
            wb.editor_adapter()
                .entity()
                .update(cx, |state, cx| state.set_selected_range(0..0, cx));
        })
    });
    vcx.simulate_keystrokes("h");
    assert_eq!(source(&wb, vcx), "halpha beta\nnext");
    finish(wb, vcx, dir);
}

#[gpui_kit::test]
fn workbench_settings_find_and_terminal_keep_their_own_input(cx: &mut TestAppContext) {
    let (wb, vcx, dir) = workbench(cx);
    vcx.simulate_keystrokes("d");
    vcx.update(|window, cx| {
        wb.update(cx, |wb, cx| {
            wb.open_settings_modal(None, window, cx);
            wb.settings_ui
                .search_input
                .update(cx, |state, cx| state.focus(window, cx));
        });
        window.draw(cx).clear(cx);
    });
    vcx.simulate_keystrokes("v i m");
    wb.read_with(vcx, |wb, cx| {
        assert_eq!(wb.settings_ui.search_input.read(cx).value(), "vim")
    });
    assert_eq!(source(&wb, vcx), "alpha beta\nnext");
    vcx.simulate_keystrokes("escape escape");
    wb.read_with(vcx, |wb, _| assert!(!wb.settings_ui.open));
    vcx.simulate_keystrokes("w");
    assert_eq!(source(&wb, vcx), "alpha beta\nnext");
    vcx.simulate_keystrokes("/");
    wb.read_with(vcx, |wb, _| assert!(wb.editor_bars.find_open));
    vcx.simulate_keystrokes("b e t a");
    wb.read_with(vcx, |wb, cx| {
        assert_eq!(wb.editor_bars.find_input.read(cx).value(), "beta")
    });
    assert_eq!(source(&wb, vcx), "alpha beta\nnext");
    vcx.simulate_keystrokes("escape");
    vcx.update(|window, cx| {
        wb.update(cx, |wb, cx| {
            wb.settings_ui.config.terminal_enabled = true;
            wb.terminal_panel.shells_detected = true;
            wb.terminal_panel_visible = true;
            let focus = cx.focus_handle();
            let weak = cx.entity().downgrade();
            let surface = cx.new(|cx| TerminalSurfaceView::new(1, focus.clone(), weak, cx));
            wb.terminal_panel.tabs.push(TerminalTab {
                id: 1,
                group_id: 1,
                group_front: true,
                surface,
                focus,
                shell: ShellChoice::new("Test shell", "pwsh.exe"),
                environment: Default::default(),
                ssh: None,
                custom_title: None,
                screen: TerminalScreen::new(
                    TerminalSize::new(80, 16),
                    DEFAULT_TERMINAL_SCROLLBACK_LINES,
                ),
                session: None,
                spawning: false,
                pid: None,
                exited_code: None,
                error_message: None,
                scroll_offset: 0,
                selection: None,
                _pump_task: Task::ready(()),
            });
            wb.terminal_panel.active_tab_id = Some(1);
            wb.focus_terminal_surface(window, cx);
            cx.notify();
        });
        window.draw(cx).clear(cx);
    });
    vcx.simulate_keystrokes("i h j k l escape");
    wb.read_with(vcx, |wb, cx| {
        let terminal = wb.terminal_panel.active_tab().unwrap().surface.read(cx);
        let sent: Vec<_> = terminal.sent_inputs.iter().flatten().copied().collect();
        assert_eq!(sent, b"ihjkl\x1b");
    });
    assert_eq!(source(&wb, vcx), "alpha beta\nnext");
    finish(wb, vcx, dir);
}

#[gpui_kit::test]
fn workbench_close_command_preserves_unsaved_document_and_open_lines_reuse_editor_commands(
    cx: &mut TestAppContext,
) {
    let (wb, vcx, dir) = workbench(cx);
    vcx.simulate_keystrokes("o z escape shift-o y escape");
    assert_eq!(source(&wb, vcx), "alpha beta\ny\nz\nnext");
    vcx.simulate_keystrokes("shift-; q enter");
    wb.read_with(vcx, |wb, cx| {
        assert!(wb.pending_close.is_some());
        assert_eq!(wb.open_tab_count(), 1);
        assert!(wb.active_tab().unwrap().meta.is_dirty());
        assert_eq!(
            wb.editor_adapter().snapshot_text(cx),
            "alpha beta\ny\nz\nnext"
        );
    });
    finish(wb, vcx, dir);
}

#[gpui_kit::test]
fn workbench_write_uses_real_save_and_close_chain(cx: &mut TestAppContext) {
    let (wb, vcx, dir) = workbench(cx);
    let file = dir.join("main.c");
    std::fs::write(&file, "int value;\n").unwrap();
    vcx.update(|window, cx| wb.update(cx, |wb, cx| wb.open_path(file.clone(), window, cx)));
    pump_until(vcx, 200, |vcx| {
        wb.read_with(vcx, |wb, _| wb.open_tab_count() == 2)
    });
    vcx.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
    vcx.simulate_keystrokes("i z escape shift-; w enter");
    pump_until(vcx, 200, |vcx| {
        wb.read_with(vcx, |wb, _| {
            let tab = wb.active_tab().unwrap();
            !tab.is_saving && !tab.meta.is_dirty()
        })
    });
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "zint value;\n");
    vcx.simulate_keystrokes("shift-; q enter");
    wb.read_with(vcx, |wb, _| {
        assert_eq!(wb.open_tab_count(), 1);
        assert!(wb.pending_close.is_none());
    });
    finish(wb, vcx, dir);
}
