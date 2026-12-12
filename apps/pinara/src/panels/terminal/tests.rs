//! Real GPUI tests for the upgraded integrated terminal UI:
//! 1. `Tab` and `Shift+Tab` stay focused on `TerminalSurfaceView` (never stolen by `Root`'s
//!    `Tab` / `TabPrev` focus navigation) and encode `b"\t"` and `b"\x1b[Z"`.
//! 2. Double-click word selection, triple-click wrapped logical line selection, `Shift+Click`
//!    extend selection, `Ctrl+Shift+A` select all, `Escape` clear selection vs `0x1b`,
//!    `Ctrl+Shift+F` inline find bar & scrollback auto-reveal, and `Ctrl+Click` file link open.
//! 3. Surface context menu builder & Tab pill context menu actions (duplicate tab with OSC CWD,
//!    inline rename override + reset, close other tabs, close exited tabs, scroll to top/bottom,
//!    middle-click close) rendering cleanly in both Light and Dark themes (`window.draw(cx).clear(cx)`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui_kit::component::{Theme, ThemeMode, menu::PopupMenu};
use gpui_kit::{
    AppContext as _, Entity, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Task,
    TestAppContext, VisualTestContext,
};
use pinara_core::settings::TerminalCursorStyle;
use pinara_core::{DEFAULT_TERMINAL_SCROLLBACK_LINES, ShellChoice, TerminalScreen, TerminalSize};
use pinara_engine::EngineRuntime;

use crate::app::{PinaraWorkbench, bind_shortcuts};
use crate::panels::terminal::{
    TerminalTab, build_terminal_surface_context_menu, build_terminal_tab_context_menu,
};
use crate::ui;
use crate::workbench::WorkbenchConfig;

mod typography;

static NEXT_TERM_TEST_ID: AtomicU64 = AtomicU64::new(1);

fn isolated_temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = NEXT_TERM_TEST_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "pinara_term_ui_{tag}_{}_{nanos}_{seq}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create isolated terminal test temp dir");
    dir
}

#[track_caller]
fn pump_until(
    vcx: &mut VisualTestContext,
    max_steps: usize,
    mut pred: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(6);
    for _ in 0..max_steps {
        vcx.run_until_parked();
        if pred(vcx) {
            return;
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(pred(vcx), "timed out waiting for GPUI test condition");
}

/// Mounts `PinaraWorkbench` inside `gpui_kit::base::Root` (so `Root`'s global `Tab` / `TabPrev`
/// focus navigation bindings and `PopupMenu` overlays are active just like production).
/// Seeds `terminal_enabled = false` during initial startup so tests don't spawn unwanted
/// background `powershell.exe` processes unless testing live spawning, then re-enables
/// `terminal_enabled = true` in memory with deterministic `TerminalTab`s.
fn mount_terminal_test_workbench<'a>(
    tag: &str,
    workspace_folder: Option<PathBuf>,
    cx: &'a mut TestAppContext,
) -> (Entity<PinaraWorkbench>, &'a mut VisualTestContext, PathBuf) {
    cx.background_executor.allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        gpui_kit::base::set_reduce_motion_preference(
            gpui_kit::base::ReduceMotionPreference::Reduce,
            cx,
        );
        ui::init_theme(ThemeMode::Light, cx);
        bind_shortcuts(cx);
    });

    let root_dir = isolated_temp_dir(tag);
    let cfg_dir = root_dir.join("config");
    std::fs::create_dir_all(&cfg_dir).expect("create config dir");
    std::fs::write(
        cfg_dir.join("settings.toml"),
        "schema_version = 1\nterminal_enabled = false\n",
    )
    .expect("seed settings.toml");

    let runtime = EngineRuntime::new().expect("engine runtime");
    let mut wb_slot = None;
    let (_root, vcx) = cx.add_window_view(|window, cx| {
        let wb = cx.new(|cx| {
            PinaraWorkbench::new_with_config(
                runtime,
                workspace_folder,
                None,
                WorkbenchConfig {
                    config_dir: Some(cfg_dir),
                    auto_probe_tools_on_startup: false,
                    ..WorkbenchConfig::default()
                },
                window,
                cx,
            )
        });
        wb_slot = Some(wb.clone());
        gpui_kit::base::Root::new(wb, window, cx)
    });
    let workbench = wb_slot.expect("mounted workbench");

    pump_until(vcx, 200, |vcx| {
        workbench.read_with(vcx, |wb, _| wb.settings_ui.config_loaded)
    });

    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.settings_ui.config.terminal_enabled = true;
            wb.terminal_panel_visible = true;
            wb.terminal_panel.shells_detected = true;
            cx.notify();
        });
        window.draw(cx).clear(cx);
    });

    (workbench, vcx, root_dir)
}

fn push_synthetic_tab(
    wb: &mut PinaraWorkbench,
    cx: &mut gpui_kit::Context<PinaraWorkbench>,
    shell: ShellChoice,
    size: TerminalSize,
    initial_bytes: &[u8],
) -> u64 {
    let tab_id = wb.terminal_panel.next_tab_id;
    wb.terminal_panel.next_tab_id += 1;
    let mut screen = TerminalScreen::new(size, DEFAULT_TERMINAL_SCROLLBACK_LINES);
    screen.process_bytes(initial_bytes);
    wb.terminal_panel.last_grid_size = size;
    let weak = cx.entity().downgrade();
    let focus = cx.focus_handle();
    let surface = cx.new(|cx| super::TerminalSurfaceView::new(tab_id, focus.clone(), weak, cx));
    wb.terminal_panel.tabs.push(TerminalTab {
        group_id: tab_id,
        group_front: true,
        surface,
        focus,
        id: tab_id,
        shell,
        environment: Default::default(),
        ssh: None,
        custom_title: None,
        screen,
        session: None,
        spawning: false,
        pid: Some(4242 + tab_id as u32),
        exited_code: None,
        error_message: None,
        scroll_offset: 0,
        selection: None,
        _pump_task: Task::ready(()),
    });
    wb.terminal_panel.active_tab_id = Some(tab_id);
    tab_id
}

#[gpui_kit::test]
fn terminal_tab_and_shift_tab_stay_focused_and_encode_completion_bytes(cx: &mut TestAppContext) {
    let (workbench, vcx, root_dir) = mount_terminal_test_workbench("tab_focus", None, cx);

    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            push_synthetic_tab(
                wb,
                cx,
                ShellChoice::new("PowerShell 7", "pwsh.exe"),
                TerminalSize::new(80, 16),
                b"PS E:\\code\\Pinara> cargo ",
            );
            wb.focus_terminal_surface(window, cx);
            cx.notify();
        });
        window.draw(cx).clear(cx);
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        window.draw(cx).clear(cx);
        let surface_focus = workbench
            .read(cx)
            .terminal_panel
            .active_tab()
            .unwrap()
            .surface
            .read(cx)
            .focus_handle();
        assert!(
            surface_focus.is_focused(window),
            "TerminalSurfaceView must hold initial focus"
        );
    });

    // Press Tab -> must NOT jump focus to toolbar buttons via Root::Tab, and must encode b"\t".
    vcx.simulate_keystrokes("tab");
    VisualTestContext::update(vcx, |window, cx| {
        window.draw(cx).clear(cx);
        let wb = workbench.read(cx);
        let surface = wb.terminal_panel.active_tab().unwrap().surface.read(cx);
        assert!(
            surface.focus_handle().is_focused(window),
            "Tab key must NOT steal focus away from TerminalSurfaceView"
        );
        assert_eq!(
            surface.sent_inputs.last().map(Vec::as_slice),
            Some(&b"\t"[..]),
            "Tab key must encode b\"\\t\" for shell completion"
        );
    });

    // Press Shift+Tab -> must NOT jump focus backward via Root::TabPrev, and must encode b"\x1b[Z".
    vcx.simulate_keystrokes("shift-tab");
    VisualTestContext::update(vcx, |window, cx| {
        window.draw(cx).clear(cx);
        let wb = workbench.read(cx);
        let surface = wb.terminal_panel.active_tab().unwrap().surface.read(cx);
        assert!(
            surface.focus_handle().is_focused(window),
            "Shift+Tab must NOT steal focus away from TerminalSurfaceView"
        );
        assert_eq!(
            surface.sent_inputs.last().map(Vec::as_slice),
            Some(&b"\x1b[Z"[..]),
            "Shift+Tab must encode reverse-tab CSI Z (b\"\\x1b[Z\")"
        );
    });

    // Also verify Ctrl+PageDown / Ctrl+PageUp switches terminal tabs (not editor tabs) and Ctrl+Shift+W closes active tab.
    let (first_id, second_id) = VisualTestContext::update(vcx, |window, cx| {
        let ids = workbench.update(cx, |wb, cx| {
            let first = wb.terminal_panel.active_tab_id.unwrap();
            let second = push_synthetic_tab(
                wb,
                cx,
                ShellChoice::new("cmd", "cmd.exe"),
                TerminalSize::new(80, 16),
                b"C:\\> ",
            );
            wb.focus_terminal_surface(window, cx);
            (first, second)
        });
        window.draw(cx).clear(cx);
        ids
    });
    assert_eq!(
        workbench.read_with(vcx, |wb, _| wb.terminal_panel.active_tab_id),
        Some(second_id)
    );
    vcx.simulate_keystrokes("ctrl-pageup");
    assert_eq!(
        workbench.read_with(vcx, |wb, _| wb.terminal_panel.active_tab_id),
        Some(first_id)
    );
    vcx.simulate_keystrokes("ctrl-pagedown");
    assert_eq!(
        workbench.read_with(vcx, |wb, _| wb.terminal_panel.active_tab_id),
        Some(second_id)
    );
    vcx.simulate_keystrokes("ctrl-shift-w");
    assert_eq!(
        workbench.read_with(vcx, |wb, _| wb.terminal_panel.tabs.len()),
        1
    );
    assert_eq!(
        workbench.read_with(vcx, |wb, _| wb.terminal_panel.active_tab_id),
        Some(first_id)
    );

    let _ = std::fs::remove_dir_all(&root_dir);
}

#[gpui_kit::test]
fn terminal_selection_gestures_find_bar_and_ctrl_click_file_link(cx: &mut TestAppContext) {
    let ws_dir = isolated_temp_dir("ws_links");
    std::fs::create_dir_all(ws_dir.join("src")).expect("create workspace src");
    std::fs::write(
        ws_dir.join("src/main.c"),
        "int line_one(void) { return 1; }\nint target_line(void) { return 2; }\nint line_three(void) { return 3; }\n",
    )
    .expect("seed src/main.c");

    let (workbench, vcx, root_dir) =
        mount_terminal_test_workbench("sel_find_links", Some(ws_dir.clone()), cx);

    // Build scrollback history + visible grid with:
    // - An older scrollback match `NEEDLE_TOKEN` near the top
    // - A visible row containing `alpha beta_word src/main.c:2:5`
    // - A long logical line that wraps across 2 physical rows!
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            let mut payload = Vec::new();
            // Emit OSC 9;9 CWD notification to verify CWD chip + relative link resolution.
            payload.extend_from_slice(format!("\x1b]9;9;{}\x07", ws_dir.display()).as_bytes());
            payload.extend_from_slice(b"history_0 NEEDLE_TOKEN first_match\r\n");
            for i in 1..28 {
                payload.extend_from_slice(format!("filler_history_line_{i:02}\r\n").as_bytes());
            }
            push_synthetic_tab(
                wb,
                cx,
                ShellChoice::new("PowerShell 7", "pwsh.exe"),
                TerminalSize::new(40, 10),
                &payload,
            );
            wb.focus_terminal_surface(window, cx);
            cx.notify();
        });
        // Two draw passes so canvas measures its real pixel bounds & syncs grid size!
        window.draw(cx).clear(cx);
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        window.draw(cx).clear(cx);
    });
    vcx.run_until_parked();

    // Feed visible lines after viewport resize has settled so column wrapping matches measured cols.
    let (word_pos, wrapped_pos, link_pos, shift_extend_pos) =
        VisualTestContext::update(vcx, |window, cx| {
            let cols = workbench
                .read(cx)
                .terminal_panel
                .active_tab()
                .unwrap()
                .screen
                .cols();
            let wrapped_long = format!("{}TAIL_WRAP", "W".repeat(cols + 6));
            workbench.update(cx, |wb, cx| {
                let tab = wb.terminal_panel.active_tab_mut().unwrap();
                // Clear visible grid while keeping scrollback? Better: append directly so scrollback stays!
                tab.screen
                    .process_bytes(b"alpha beta_word src/main.c:2:5 NEEDLE_TOKEN\r\n");
                tab.screen
                    .process_bytes(format!("{wrapped_long}\r\n").as_bytes());
                cx.notify();
            });
            window.draw(cx).clear(cx);

            let wb = workbench.read(cx);
            let tab = wb.terminal_panel.active_tab().unwrap();
            let top = tab.top_visible_line();
            // Locate exact visible row index of "alpha beta_word..." and wrapped line.
            let mut word_vis_row = 0usize;
            let mut wrap_vis_row = 0usize;
            for r in 0..tab.screen.rows() {
                if let Some(line) = tab.screen.line(top + r) {
                    let txt = line.plain_text();
                    if txt.contains("beta_word") {
                        word_vis_row = r;
                    }
                    if txt.contains("WWWWWWWWWW") && wrap_vis_row == 0 {
                        wrap_vis_row = r;
                    }
                }
            }
            let surface = wb.terminal_panel.active_tab().unwrap().surface.read(cx);
            (
                surface.cell_center_pixel(word_vis_row, 8), // inside `beta_word`
                surface.cell_center_pixel(wrap_vis_row, 4), // inside wrapped logical line
                surface.cell_center_pixel(word_vis_row, 20), // inside `src/main.c:2:5`
                surface.cell_center_pixel(word_vis_row, 14), // end of `beta_word`
            )
        });

    // 1) Double-click selects `beta_word`.
    vcx.simulate_event(MouseDownEvent {
        position: word_pos,
        modifiers: Modifiers::default(),
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    vcx.simulate_event(MouseUpEvent {
        position: word_pos,
        modifiers: Modifiers::default(),
        button: MouseButton::Left,
        click_count: 2,
    });
    VisualTestContext::update(vcx, |_window, cx| {
        let wb = workbench.read(cx);
        let tab = wb.terminal_panel.active_tab().unwrap();
        let sel = tab.selection.expect("double-click word selection");
        assert_eq!(tab.screen.extract_selection_text(sel), "beta_word");
    });

    // 2) Shift+Click extends selection head!
    vcx.simulate_event(MouseDownEvent {
        position: shift_extend_pos,
        modifiers: Modifiers {
            shift: true,
            ..Modifiers::default()
        },
        button: MouseButton::Left,
        click_count: 1,
        first_mouse: false,
    });
    vcx.simulate_event(MouseUpEvent {
        position: shift_extend_pos,
        modifiers: Modifiers {
            shift: true,
            ..Modifiers::default()
        },
        button: MouseButton::Left,
        click_count: 1,
    });
    VisualTestContext::update(vcx, |_window, cx| {
        let wb = workbench.read(cx);
        let tab = wb.terminal_panel.active_tab().unwrap();
        assert!(tab.selection.is_some_and(|s| !s.is_empty()));
    });

    // 3) Escape clears non-empty selection first; second Escape sends 0x1b to PTY.
    vcx.simulate_keystrokes("escape");
    VisualTestContext::update(vcx, |_window, cx| {
        let wb = workbench.read(cx);
        assert!(wb.terminal_panel.active_tab().unwrap().selection.is_none());
    });
    vcx.simulate_keystrokes("escape");
    VisualTestContext::update(vcx, |_window, cx| {
        let wb = workbench.read(cx);
        assert_eq!(
            wb.terminal_panel
                .active_tab()
                .unwrap()
                .surface
                .read(cx)
                .sent_inputs
                .last()
                .map(Vec::as_slice),
            Some(&[0x1b][..])
        );
    });

    // 4) Triple-click selects the entire wrapped logical line (including `TAIL_WRAP` on next row).
    vcx.simulate_event(MouseDownEvent {
        position: wrapped_pos,
        modifiers: Modifiers::default(),
        button: MouseButton::Left,
        click_count: 3,
        first_mouse: false,
    });
    vcx.simulate_event(MouseUpEvent {
        position: wrapped_pos,
        modifiers: Modifiers::default(),
        button: MouseButton::Left,
        click_count: 3,
    });
    VisualTestContext::update(vcx, |_window, cx| {
        let wb = workbench.read(cx);
        let tab = wb.terminal_panel.active_tab().unwrap();
        let sel = tab.selection.expect("triple-click wrapped line selection");
        let extracted = tab.screen.extract_selection_text(sel);
        assert!(
            extracted.starts_with("WWWWWW") && extracted.contains("TAIL_WRAP"),
            "triple-click must select across wrapped physical rows, got: {extracted:?}"
        );
    });

    // 5) Ctrl+Shift+A selects all terminal output across scrollback + visible grid.
    vcx.simulate_keystrokes("ctrl-shift-a");
    VisualTestContext::update(vcx, |_window, cx| {
        let wb = workbench.read(cx);
        let tab = wb.terminal_panel.active_tab().unwrap();
        let sel = tab.selection.expect("Ctrl+Shift+A full selection");
        let all_txt = tab.screen.extract_selection_text(sel);
        assert!(all_txt.contains("history_0 NEEDLE_TOKEN"));
        assert!(all_txt.contains("TAIL_WRAP"));
    });
    // Clear selection before testing Ctrl+Shift+F so Find doesn't seed from multi-line selection.
    vcx.simulate_keystrokes("escape");

    // 6) Ctrl+Shift+F opens inline Find bar, finds both scrollback & visible matches, and scrolls
    //    into scrollback when jumping to the earlier match!
    vcx.simulate_keystrokes("ctrl-shift-f");
    VisualTestContext::update(vcx, |window, cx| {
        window.draw(cx).clear(cx);
        assert!(workbench.read(cx).terminal_panel.find_open);
        workbench.update(cx, |wb, cx| {
            wb.set_terminal_find_query("needle_token", window, cx);
        });
        window.draw(cx).clear(cx);
        let wb = workbench.read(cx);
        assert_eq!(
            wb.terminal_panel.find_matches.len(),
            2,
            "case-insensitive search must locate both scrollback and visible matches"
        );
    });

    // Jump to previous match (in scrollback history line 0) -> must auto-scroll scroll_offset > 0
    // and render the floating "Scroll to bottom" pill cleanly!
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.terminal_find_prev(cx);
        });
        window.draw(cx).clear(cx);
        let wb = workbench.read(cx);
        assert_eq!(wb.terminal_panel.find_active_ix, 0);
        assert!(
            wb.terminal_panel.active_tab().unwrap().scroll_offset > 0,
            "revealing scrollback match must adjust scroll_offset > 0"
        );

        // Toggle case-sensitive (`Aa`) -> lowercase `needle_token` should have 0 matches against `NEEDLE_TOKEN`.
        workbench.update(cx, |wb, cx| {
            wb.toggle_terminal_find_case_sensitive(cx);
        });
        window.draw(cx).clear(cx);
        assert_eq!(workbench.read(cx).terminal_panel.find_matches.len(), 0);

        // Close find bar & scroll back to bottom -> focus returns to TerminalSurfaceView.
        workbench.update(cx, |wb, cx| {
            wb.close_terminal_find_bar(window, cx);
            wb.scroll_active_terminal_to_bottom(cx);
        });
        window.draw(cx).clear(cx);
        let wb = workbench.read(cx);
        assert!(!wb.terminal_panel.find_open);
        assert!(
            wb.terminal_panel
                .active_tab()
                .unwrap()
                .surface
                .read(cx)
                .focus_handle()
                .is_focused(window)
        );
    });

    // 7) Ctrl+Left Click on `src/main.c:2:5` opens `src/main.c` in Pinara's editor at line 2!
    vcx.simulate_event(MouseDownEvent {
        position: link_pos,
        modifiers: Modifiers {
            control: true,
            ..Modifiers::default()
        },
        button: MouseButton::Left,
        click_count: 1,
        first_mouse: false,
    });
    vcx.simulate_event(MouseUpEvent {
        position: link_pos,
        modifiers: Modifiers {
            control: true,
            ..Modifiers::default()
        },
        button: MouseButton::Left,
        click_count: 1,
    });
    pump_until(vcx, 400, |vcx| {
        workbench.read_with(vcx, |wb, cx| {
            wb.tab_strip
                .active_id()
                .and_then(|id| wb.tabs.get(&id))
                .is_some_and(|tab| {
                    tab.meta.path.ends_with("main.c") && tab.editor.cursor_position(cx).line == 1
                })
        })
    });

    let _ = std::fs::remove_dir_all(&ws_dir);
    let _ = std::fs::remove_dir_all(&root_dir);
}

#[gpui_kit::test]
fn terminal_context_menus_tab_management_and_light_dark_rendering(cx: &mut TestAppContext) {
    let cwd_dir = isolated_temp_dir("dup_cwd");
    let (workbench, vcx, root_dir) = mount_terminal_test_workbench("ctx_menus_themes", None, cx);

    let (tab1_id, tab2_id, tab3_id) = VisualTestContext::update(vcx, |window, cx| {
        let ids = workbench.update(cx, |wb, cx| {
            let mut scroll_payload = Vec::new();
            scroll_payload
                .extend_from_slice(format!("\x1b]9;9;{}\x07", cwd_dir.display()).as_bytes());
            for i in 0..30 {
                scroll_payload.extend_from_slice(format!("log line {i}\r\n").as_bytes());
            }
            let t1 = push_synthetic_tab(
                wb,
                cx,
                ShellChoice::new("PowerShell 7", "pwsh.exe"),
                TerminalSize::new(80, 10),
                &scroll_payload,
            );
            let t2 = push_synthetic_tab(
                wb,
                cx,
                ShellChoice::new("Command Prompt", "cmd.exe"),
                TerminalSize::new(80, 10),
                b"C:\\> exit 1\r\n",
            );
            // Mark tab 2 as exited with non-zero exit code 1 (verifies danger exit badge rendering!).
            wb.terminal_panel.tab_mut(t2).unwrap().exited_code = Some(1);

            let t3 = push_synthetic_tab(
                wb,
                cx,
                ShellChoice::new("Git Bash", "bash.exe --login -i"),
                TerminalSize::new(80, 10),
                b"$ echo ok\r\n",
            );
            wb.select_terminal_tab(t1, window, cx);
            (t1, t2, t3)
        });
        window.draw(cx).clear(cx);
        ids
    });

    // 1) Build both Surface Context Menu & Tab Pill Context Menu and verify non-empty + actions.
    VisualTestContext::update(vcx, |window, cx| {
        let surface_menu = PopupMenu::build(window, cx, |menu, window, cx| {
            build_terminal_surface_context_menu(workbench.clone(), menu, window, cx)
        });
        assert!(!surface_menu.read(cx).is_empty());

        let tab_menu = PopupMenu::build(window, cx, |menu, window, cx| {
            build_terminal_tab_context_menu(workbench.clone(), tab1_id, menu, window, cx)
        });
        assert!(!tab_menu.read(cx).is_empty());
    });

    // 2) Scroll to top / bottom actions & cursor styles (`Bar`, `Block`, `Underline`) render cleanly
    //    in BOTH Light and Dark themes!
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.scroll_active_terminal_to_top(cx);
            assert!(wb.terminal_panel.active_tab().unwrap().scroll_offset > 0);
        });
        window.draw(cx).clear(cx);

        workbench.update(cx, |wb, cx| {
            wb.scroll_active_terminal_to_bottom(cx);
            assert_eq!(wb.terminal_panel.active_tab().unwrap().scroll_offset, 0);
        });

        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            Theme::change(mode, None, cx);
            for style in [
                TerminalCursorStyle::Bar,
                TerminalCursorStyle::Block,
                TerminalCursorStyle::Underline,
            ] {
                workbench.update(cx, |wb, cx| {
                    wb.settings_ui.config.terminal_cursor_style = style;
                    wb.settings_ui.config.terminal_line_height_percent = 152;
                    cx.notify();
                });
                window.draw(cx).clear(cx);
            }
        }
    });

    // 3) Inline Tab Rename: begin rename -> commit custom title -> render -> empty string resets to auto title!
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.begin_rename_terminal_tab(tab1_id, window, cx);
            assert_eq!(wb.terminal_panel.renaming_tab_id, Some(tab1_id));
            let rename_input = wb.terminal_panel.rename_input.clone().unwrap();
            rename_input.update(cx, |state, cx| {
                state.set_value("Firmware Build", window, cx);
            });
        });
        // Render while inline rename Input is mounted inside the 26px tab pill!
        window.draw(cx).clear(cx);

        workbench.update(cx, |wb, cx| {
            wb.commit_terminal_tab_rename(window, cx);
            assert_eq!(wb.terminal_panel.renaming_tab_id, None);
            assert_eq!(
                wb.terminal_panel.tab(tab1_id).unwrap().base_label(),
                "Firmware Build"
            );

            // Empty string clears custom_title back to auto shell title ("PowerShell 7").
            wb.begin_rename_terminal_tab(tab1_id, window, cx);
            let rename_input = wb.terminal_panel.rename_input.clone().unwrap();
            rename_input.update(cx, |state, cx| {
                state.set_value("   ", window, cx);
            });
            wb.commit_terminal_tab_rename(window, cx);
            assert_eq!(wb.terminal_panel.tab(tab1_id).unwrap().custom_title, None);
            assert_eq!(
                wb.terminal_panel.tab(tab1_id).unwrap().base_label(),
                "PowerShell 7"
            );
        });
        window.draw(cx).clear(cx);
    });

    // 4) Close Exited Tabs -> removes exited `tab2_id` while keeping `tab1_id` and `tab3_id`!
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            assert_eq!(wb.terminal_panel.tabs.len(), 3);
            wb.close_exited_terminal_tabs(window, cx);
            assert_eq!(wb.terminal_panel.tabs.len(), 2);
            assert!(wb.terminal_panel.tab(tab2_id).is_none());
            assert!(wb.terminal_panel.tab(tab1_id).is_some());
            assert!(wb.terminal_panel.tab(tab3_id).is_some());
        });
        window.draw(cx).clear(cx);
    });

    // 5) Copy Launch Command & Copy Working Directory actions.
    VisualTestContext::update(vcx, |_window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.copy_terminal_tab_launch_command(tab1_id, cx);
        });
        assert_eq!(
            cx.read_from_clipboard().and_then(|i| i.text()).as_deref(),
            Some("pwsh.exe")
        );

        workbench.update(cx, |wb, cx| {
            wb.copy_terminal_tab_cwd(tab1_id, cx);
        });
        let expected_cwd = cwd_dir.display().to_string();
        assert_eq!(
            cx.read_from_clipboard().and_then(|i| i.text()).as_deref(),
            Some(expected_cwd.as_str())
        );
    });

    // 6) Duplicate Tab spawns a new tab with the same `ShellChoice` (using `cmd.exe /c exit 0` so
    //    even live ConPTY spawn finishes cleanly and exercises process cleanup!), then Close Other Tabs!
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.terminal_panel.tab_mut(tab1_id).unwrap().shell =
                ShellChoice::new("cmd", "cmd.exe /c echo duplicated_ok");
            wb.duplicate_terminal_tab(tab1_id, window, cx);
            assert_eq!(wb.terminal_panel.tabs.len(), 3);
            let dup = wb.terminal_panel.tabs.last().unwrap();
            assert_ne!(dup.id, tab1_id);
            assert_eq!(dup.shell.command, "cmd.exe /c echo duplicated_ok");

            // Close Other Tabs keeping `tab1_id` -> terminates duplicated session & removes `tab3_id`!
            wb.close_other_terminal_tabs(tab1_id, window, cx);
            assert_eq!(wb.terminal_panel.tabs.len(), 1);
            assert_eq!(wb.terminal_panel.active_tab_id, Some(tab1_id));
        });
        window.draw(cx).clear(cx);
    });

    let _ = std::fs::remove_dir_all(&cwd_dir);
    let _ = std::fs::remove_dir_all(&root_dir);
}

#[cfg(windows)]
#[gpui_kit::test]
fn terminal_split_routes_completion_and_reports_each_pane_size(cx: &mut TestAppContext) {
    let cwd = isolated_temp_dir("split_workspace");
    std::fs::write(cwd.join("pinara-complete.txt"), "").unwrap();
    let (workbench, vcx, root) = mount_terminal_test_workbench("split", Some(cwd.clone()), cx);

    let original = VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.spawn_terminal_tab_with_shell(
                ShellChoice::new("PowerShell", "powershell.exe -NoLogo -NoProfile"),
                true,
                window,
                cx,
            );
            wb.terminal_panel.active_tab_id.unwrap()
        })
    });
    let ready = |vcx: &mut VisualTestContext, id| {
        workbench.read_with(vcx, |wb, _| {
            wb.terminal_panel
                .tab(id)
                .unwrap()
                .screen
                .dump_plain_text()
                .contains(">")
        })
    };
    pump_until(vcx, 1200, |vcx| ready(vcx, original));
    let second = VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.split_active_terminal(window, cx);
            assert_eq!(wb.terminal_panel.groups().count(), 1);
            assert_eq!(wb.terminal_panel.tabs.len(), 2);
            wb.terminal_panel.active_tab_id.unwrap()
        })
    });
    pump_until(vcx, 1200, |vcx| ready(vcx, second));
    VisualTestContext::update(vcx, |window, cx| {
        window.draw(cx).clear(cx);
        workbench.update(cx, |wb, cx| {
            let panel = &wb.terminal_panel;
            let left = panel.tab(original).unwrap();
            let right = panel.tab(second).unwrap();
            assert_ne!(left.pid, right.pid);
            assert!(
                left.surface.read(cx).cell_center_pixel(0, 0).x
                    < right.surface.read(cx).cell_center_pixel(0, 0).x
            );
            wb.send_active_terminal_input(b"Get-Item .\\pinara-comp".to_vec(), cx);
        });
    });
    vcx.simulate_keystrokes("tab");
    // The prompt includes the host temp path, so completion can wrap across pane rows.
    let completed = |screen: &TerminalScreen| {
        screen
            .dump_plain_text()
            .replace('\n', "")
            .contains("pinara-complete.txt")
    };
    pump_until(vcx, 800, |vcx| {
        workbench.read_with(vcx, |wb, _| {
            completed(&wb.terminal_panel.tab(second).unwrap().screen)
        })
    });
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            assert!(!wb.terminal_panel.tab(original).unwrap().screen.dump_plain_text().contains("Get-Item"));
            wb.select_terminal_tab(original, window, cx);
            wb.send_active_terminal_input(b"Write-Output ('SIZE=' + [Console]::WindowWidth + 'x' + [Console]::WindowHeight)\r".to_vec(), cx);
        });
    });
    pump_until(vcx, 800, |vcx| {
        workbench.read_with(vcx, |wb, _| {
            let screen = &wb.terminal_panel.tab(original).unwrap().screen;
            screen
                .dump_plain_text()
                .lines()
                .any(|l| l.trim() == format!("SIZE={}x{}", screen.cols(), screen.rows()))
        })
    });
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.close_terminal_tab(original, window, cx);
            assert_eq!(wb.terminal_panel.active_tab_id, Some(second));
            assert!(completed(&wb.terminal_panel.active_tab().unwrap().screen));
            wb.close_terminal_group(second, window, cx);
            assert!(wb.terminal_panel.tabs.is_empty());
        });
    });
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(cwd);
}

#[gpui_kit::test]
fn terminal_overflow_reveals_active_tab_after_switch_and_reorder(cx: &mut TestAppContext) {
    let (wb, vcx, root) = mount_terminal_test_workbench("overflow", None, cx);
    let (first, last) = VisualTestContext::update(vcx, |window, cx| {
        let ids = wb.update(cx, |wb, cx| {
            let ids: Vec<_> = (0..32)
                .map(|i| {
                    push_synthetic_tab(
                        wb,
                        cx,
                        ShellChoice::new(format!("PowerShell {i}"), "powershell.exe"),
                        TerminalSize::DEFAULT,
                        b"> ",
                    )
                })
                .collect();
            let (first, last) = (ids[0], ids[31]);
            wb.terminal_panel.activate(last);
            cx.notify();
            (first, last)
        });
        window.draw(cx).clear(cx);
        ids
    });
    VisualTestContext::update(vcx, |window, cx| {
        window.draw(cx).clear(cx);
        let scroll = wb.read(cx).terminal_panel.tab_scroll_handle.clone();
        assert!(scroll.offset().x < gpui_kit::px(0.));
        let right = scroll.bounds_for_item(31).unwrap().right() + scroll.offset().x;
        assert!(right <= scroll.bounds().right() + gpui_kit::px(1.));
        wb.update(cx, |wb, cx| {
            wb.terminal_panel.move_group(last, first);
            assert_eq!(wb.terminal_panel.tabs[0].id, last);
            wb.select_next_terminal_tab(window, cx);
            assert_eq!(wb.terminal_panel.active_tab_id, Some(first));
        });
        window.draw(cx).clear(cx);
        let left = scroll.bounds_for_item(1).unwrap().left() + scroll.offset().x;
        assert!(left >= scroll.bounds().left() - gpui_kit::px(1.));
    });
    let _ = std::fs::remove_dir_all(root);
}
