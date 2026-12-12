use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::component::{
    ThemeMode,
    input::{InputEvent, Redo, Undo},
};
use gpui_kit::{
    AppContext as _, EntityInputHandler as _, Focusable as _, TestAppContext, VisualTestContext,
};
use pinara_engine::EngineRuntime;

use super::*;
use crate::app::bind_shortcuts;
use crate::workbench::WorkbenchConfig;

pub(crate) fn mount<'a>(
    text: &str,
    cx: &'a mut TestAppContext,
) -> (Entity<PinaraWorkbench>, &'a mut VisualTestContext, PathBuf) {
    cx.background_executor.allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::init_theme(ThemeMode::Light, cx);
        gpui_kit::base::set_reduce_motion_preference(
            gpui_kit::base::ReduceMotionPreference::Reduce,
            cx,
        );
        bind_shortcuts(cx);
    });
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory =
        std::env::temp_dir().join(format!("pinara-find-{}-{unique}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("settings.toml"),
        "schema_version = 1\nterminal_enabled = false\nshow_bottom_panel_on_startup = false\n",
    )
    .unwrap();
    let runtime = EngineRuntime::new().unwrap();
    let mut workbench = None;
    let (_, vcx) = cx.add_window_view(|window, cx| {
        let wb = cx.new(|cx| {
            PinaraWorkbench::new_with_config(
                runtime,
                None,
                None,
                WorkbenchConfig {
                    config_dir: Some(directory.clone()),
                    auto_probe_tools_on_startup: false,
                    ..WorkbenchConfig::default()
                },
                window,
                cx,
            )
        });
        workbench = Some(wb.clone());
        gpui_kit::base::Root::new(wb, window, cx)
    });
    let workbench = workbench.unwrap();
    for _ in 0..600 {
        vcx.run_until_parked();
        if workbench.read_with(vcx, |wb, _| wb.settings_ui.config_loaded) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(workbench.read_with(vcx, |wb, _| wb.settings_ui.config_loaded));
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.new_untitled_tab(window, cx);
            wb.active_tab()
                .unwrap()
                .editor
                .entity()
                .update(cx, |state, cx| {
                    state.set_value(text.to_string(), window, cx);
                    state.set_selected_range(0..0, cx);
                });
        });
        window.draw(cx).clear(cx);
    });
    vcx.run_until_parked();
    (workbench, vcx, directory)
}

pub(crate) fn finish(
    workbench: Entity<PinaraWorkbench>,
    vcx: &mut VisualTestContext,
    directory: PathBuf,
) {
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| wb.finalize_window_close(window, cx));
    });
    vcx.run_until_parked();
    drop(workbench);
    std::fs::remove_dir_all(directory).unwrap();
}

fn set_query(
    wb: &mut PinaraWorkbench,
    query: &str,
    window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) {
    wb.editor_bars.find_input.update(cx, |input, cx| {
        input.set_value(query.to_string(), window, cx);
    });
    wb.sync_editor_find_query(cx);
}

fn set_replacement(
    wb: &mut PinaraWorkbench,
    replacement: &str,
    window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) {
    wb.editor_bars.replace_input.update(cx, |input, cx| {
        input.set_value(replacement.to_string(), window, cx);
    });
}

#[gpui_kit::test]
fn find_navigation_options_select_all_and_escape_use_native_selections(cx: &mut TestAppContext) {
    let initial = "pin PIN spin pin_name\r\n灯🚀 pin";
    let (workbench, vcx, directory) = mount(initial, cx);
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_editor_find_bar(false, window, cx);
            set_query(wb, "pin", window, cx);
            assert_eq!(wb.editor_bars.search.matches.len(), 5);
            wb.editor_bars.search.whole_word = true;
            wb.sync_editor_find_query(cx);
            assert_eq!(wb.editor_bars.search.matches.len(), 3);
            wb.editor_bars.case_insensitive = false;
            wb.sync_editor_find_query(cx);
            assert_eq!(wb.editor_bars.search.matches, vec![0..3, 31..34]);
        });
        window.draw(cx).clear(cx);
    });
    vcx.simulate_keystrokes("enter");
    workbench.read_with(vcx, |wb, cx| {
        assert_eq!(
            wb.active_tab().unwrap().editor.selected_byte_range(cx),
            31..34
        );
        assert_eq!(wb.editor_bars.search.current, Some(1));
    });
    vcx.simulate_keystrokes("shift-enter");
    workbench.read_with(vcx, |wb, cx| {
        assert_eq!(
            wb.active_tab().unwrap().editor.selected_byte_range(cx),
            0..3
        );
        assert_eq!(wb.editor_bars.search.current, Some(0));
    });
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.editor_find_select_all(window, cx);
            let state = wb.active_tab().unwrap().editor.entity().read(cx);
            assert_eq!(state.selections(), vec![(0..3, false), (31..34, false)]);
            assert_eq!(state.text().to_string(), initial);
            wb.editor_bars
                .find_input
                .update(cx, |input, cx| input.focus(window, cx));
        });
        window.draw(cx).clear(cx);
    });
    vcx.simulate_keystrokes("escape");
    VisualTestContext::update(vcx, |window, cx| {
        workbench.read_with(cx, |wb, cx| {
            assert!(!wb.editor_bars.find_open);
            assert!(
                wb.active_tab()
                    .unwrap()
                    .editor
                    .entity()
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
            );
            assert!(wb.editor_bars.search.decorations.is_none());
        });
    });
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn find_bar_option_and_replace_shortcuts_keep_the_correct_focus(cx: &mut TestAppContext) {
    let (workbench, vcx, directory) = mount("Pin pin pin_name", cx);
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_editor_find_bar(true, window, cx);
            set_query(wb, "pin", window, cx);
        });
        window.draw(cx).clear(cx);
    });
    vcx.simulate_keystrokes("alt-c alt-w alt-r");
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            assert!(!wb.editor_bars.case_insensitive);
            assert!(wb.editor_bars.search.whole_word);
            assert!(wb.editor_bars.search.regular_expression);
            assert_eq!(wb.editor_bars.search.matches, vec![4..7]);
            assert!(
                wb.editor_bars
                    .find_input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
            );
            set_query(wb, "Pin|pin", window, cx);
        });
    });
    vcx.simulate_keystrokes("alt-enter");
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            let editor = wb.active_tab().unwrap().editor.entity();
            assert_eq!(
                editor.read(cx).selections(),
                vec![(0..3, false), (4..7, false)]
            );
            assert!(editor.read(cx).focus_handle(cx).is_focused(window));
            set_query(wb, "pin", window, cx);
            set_replacement(wb, "done", window, cx);
            wb.editor_bars
                .replace_input
                .update(cx, |input, cx| input.focus(window, cx));
        });
        window.draw(cx).clear(cx);
    });
    vcx.simulate_keystrokes("ctrl-alt-enter");
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        workbench.read_with(cx, |wb, cx| {
            assert_eq!(
                wb.active_tab().unwrap().editor.snapshot_text(cx),
                "Pin done pin_name"
            );
            assert!(
                wb.editor_bars
                    .replace_input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
            );
        });
    });
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn regex_replace_all_is_one_native_undo_and_redo_with_unicode_and_crlf(cx: &mut TestAppContext) {
    let initial = "🚀灯12 / 灯7\r\nunchanged\r\n";
    let (workbench, vcx, directory) = mount(initial, cx);
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_editor_find_bar(true, window, cx);
            wb.editor_bars.search.regular_expression = true;
            set_query(wb, r"(?P<key>灯)(\d+)", window, cx);
            set_replacement(wb, "${key}=$2$$", window, cx);
            wb.editor_replace_all(window, cx);
            assert_eq!(
                wb.active_tab().unwrap().editor.snapshot_text(cx),
                "🚀灯=12$ / 灯=7$\r\nunchanged\r\n"
            );
            wb.active_tab()
                .unwrap()
                .editor
                .entity()
                .update(cx, |state, cx| state.focus(window, cx));
        });
    });
    vcx.run_until_parked();
    workbench.read_with(vcx, |wb, _| {
        assert!(wb.active_tab().unwrap().meta.is_dirty());
        assert!(wb.editor_bars.search.matches.is_empty());
    });
    VisualTestContext::update(vcx, |window, cx| window.dispatch_action(Box::new(Undo), cx));
    vcx.run_until_parked();
    workbench.read_with(vcx, |wb, cx| {
        assert_eq!(wb.active_tab().unwrap().editor.snapshot_text(cx), initial);
        assert_eq!(wb.editor_bars.search.matches.len(), 2);
    });
    VisualTestContext::update(vcx, |window, cx| window.dispatch_action(Box::new(Redo), cx));
    vcx.run_until_parked();
    workbench.read_with(vcx, |wb, cx| {
        assert_eq!(
            wb.active_tab().unwrap().editor.snapshot_text(cx),
            "🚀灯=12$ / 灯=7$\r\nunchanged\r\n"
        );
    });
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn opening_replace_preserves_the_regex_query_and_selected_text_is_seeded_literally(
    cx: &mut TestAppContext,
) {
    let (workbench, vcx, directory) = mount("a.b aXb", cx);
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.active_tab()
                .unwrap()
                .editor
                .entity()
                .update(cx, |state, cx| state.set_selected_range(0..3, cx));
            wb.editor_bars.search.regular_expression = true;
            wb.open_editor_find_bar(false, window, cx);
            assert_eq!(wb.editor_bars.find_input.read(cx).value().as_ref(), r"a\.b");
            assert_eq!(wb.editor_bars.search.matches, vec![0..3]);
            set_query(wb, "a.b", window, cx);
            assert_eq!(wb.editor_bars.search.matches, vec![0..3, 4..7]);
            wb.open_editor_find_bar(true, window, cx);
            assert_eq!(wb.editor_bars.find_input.read(cx).value().as_ref(), "a.b");
            assert_eq!(wb.editor_bars.search.matches.len(), 2);
            assert!(wb.editor_bars.replace_open);
        });
    });
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn selection_search_tracks_replacement_and_undo_without_touching_outside_matches(
    cx: &mut TestAppContext,
) {
    let initial = "pin | pin pin | pin";
    let (workbench, vcx, directory) = mount(initial, cx);
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.active_tab()
                .unwrap()
                .editor
                .entity()
                .update(cx, |state, cx| state.set_selected_range(6..13, cx));
            wb.open_editor_find_bar(true, window, cx);
            set_query(wb, "pin", window, cx);
            wb.editor_find_toggle_selection(cx);
            assert_eq!(wb.editor_bars.search.matches, vec![6..9, 10..13]);
            set_replacement(wb, "long灯", window, cx);
            wb.editor_replace_all(window, cx);
            wb.active_tab()
                .unwrap()
                .editor
                .entity()
                .update(cx, |state, cx| state.focus(window, cx));
        });
    });
    vcx.run_until_parked();
    workbench.read_with(vcx, |wb, cx| {
        assert_eq!(
            wb.active_tab().unwrap().editor.snapshot_text(cx),
            "pin | long灯 long灯 | pin"
        );
        assert_eq!(wb.editor_bars.search.selection, Some(6..21));
        assert!(wb.editor_bars.search.matches.is_empty());
    });
    VisualTestContext::update(vcx, |window, cx| window.dispatch_action(Box::new(Undo), cx));
    vcx.run_until_parked();
    workbench.read_with(vcx, |wb, cx| {
        assert_eq!(wb.active_tab().unwrap().editor.snapshot_text(cx), initial);
        assert_eq!(wb.editor_bars.search.selection, Some(6..13));
        assert_eq!(wb.editor_bars.search.matches, vec![6..9, 10..13]);
    });
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn replacement_rejects_manual_disk_and_native_readonly_states(cx: &mut TestAppContext) {
    let (workbench, vcx, directory) = mount("pin pin", cx);
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_editor_find_bar(true, window, cx);
            set_query(wb, "pin", window, cx);
            set_replacement(wb, "changed", window, cx);
            wb.active_tab_mut()
                .unwrap()
                .editor
                .set_manual_readonly(true, cx);
            wb.editor_replace_current(window, cx);
            wb.editor_replace_all(window, cx);
            assert_eq!(wb.active_tab().unwrap().editor.snapshot_text(cx), "pin pin");
            wb.active_tab_mut()
                .unwrap()
                .editor
                .set_manual_readonly(false, cx);
            wb.active_tab_mut().unwrap().meta.disk_metadata.read_only = true;
            wb.editor_replace_all(window, cx);
            assert_eq!(wb.active_tab().unwrap().editor.snapshot_text(cx), "pin pin");
            wb.active_tab_mut().unwrap().meta.disk_metadata.read_only = false;
            wb.active_tab()
                .unwrap()
                .editor
                .entity()
                .update(cx, |state, cx| state.set_readonly(true, cx));
            wb.editor_replace_all(window, cx);
            assert_eq!(wb.active_tab().unwrap().editor.snapshot_text(cx), "pin pin");
        });
    });
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn document_switch_rebinds_query_clears_scope_and_disposes_old_highlights(cx: &mut TestAppContext) {
    let (workbench, vcx, directory) = mount("pin pin", cx);
    let (first, previous_decorations) = VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            let first = wb.active_tab().unwrap().meta.id;
            wb.active_tab()
                .unwrap()
                .editor
                .entity()
                .update(cx, |state, cx| state.set_selected_range(0..3, cx));
            wb.open_editor_find_bar(true, window, cx);
            wb.editor_find_toggle_selection(cx);
            let decorations = wb.editor_bars.search.decorations.clone().unwrap();
            wb.new_untitled_tab(window, cx);
            wb.active_tab()
                .unwrap()
                .editor
                .entity()
                .update(cx, |state, cx| {
                    state.set_value("another pin".to_string(), window, cx)
                });
            (first, decorations)
        })
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            assert_eq!(wb.editor_bars.search.document, wb.tab_strip.active_id());
            assert!(!wb.editor_bars.search.in_selection);
            assert_eq!(wb.editor_bars.search.matches, vec![8..11]);
            assert!(previous_decorations.get_ranges(cx).is_empty());
            set_replacement(wb, "done", window, cx);
            wb.editor_replace_all(window, cx);
            assert_eq!(
                wb.active_tab().unwrap().editor.snapshot_text(cx),
                "another done"
            );
            assert_eq!(wb.tabs[&first].editor.snapshot_text(cx), "pin pin");
            wb.activate_tab(first, window, cx);
        });
    });
    vcx.run_until_parked();
    workbench.read_with(vcx, |wb, _| {
        assert_eq!(wb.editor_bars.search.matches.len(), 2)
    });
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn composing_inputs_and_editor_keep_ownership_of_enter_escape_and_replacement(
    cx: &mut TestAppContext,
) {
    let (workbench, vcx, directory) = mount("pin pin", cx);
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_editor_find_bar(true, window, cx);
            set_query(wb, "pin", window, cx);
            set_replacement(wb, "new", window, cx);
            wb.editor_bars.find_input.update(cx, |input, cx| {
                input.select_all(window, cx);
                input.replace_and_mark_text_in_range(None, "p", None, window, cx);
                cx.emit(InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                });
            });
            wb.editor_replace_all(window, cx);
            assert!(!wb.close_editor_bars(window, cx));
            assert_eq!(wb.active_tab().unwrap().editor.snapshot_text(cx), "pin pin");
            assert_eq!(wb.editor_bars.search.matches.len(), 2);
        });
        window.draw(cx).clear(cx);
    });
    vcx.simulate_keystrokes("alt-c alt-w alt-r alt-enter ctrl-alt-enter escape");
    vcx.run_until_parked();
    workbench.read_with(vcx, |wb, cx| {
        assert!(wb.editor_bars.find_open);
        assert!(wb.editor_bars.find_input.read(cx).is_composing());
        assert!(wb.editor_bars.case_insensitive);
        assert!(!wb.editor_bars.search.whole_word);
        assert!(!wb.editor_bars.search.regular_expression);
        assert_eq!(
            wb.active_tab().unwrap().editor.selected_byte_range(cx),
            0..3
        );
    });
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.editor_bars.find_input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "pin", window, cx);
            });
        });
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            assert_eq!(wb.editor_bars.search.matches.len(), 2);
            wb.active_tab()
                .unwrap()
                .editor
                .entity()
                .update(cx, |state, cx| {
                    state.set_selected_range(7..7, cx);
                    state.replace_and_mark_text_in_range(None, "draft", None, window, cx);
                });
            let composing_text = wb.active_tab().unwrap().editor.snapshot_text(cx);
            wb.editor_replace_all(window, cx);
            wb.open_goto_line_bar(window, cx);
            assert_eq!(
                wb.active_tab().unwrap().editor.snapshot_text(cx),
                composing_text
            );
            assert!(!wb.editor_bars.goto_open);
            wb.active_tab()
                .unwrap()
                .editor
                .entity()
                .update(cx, |state, cx| {
                    state.replace_text_in_range(None, "灯", window, cx);
                });
        });
    });
    vcx.run_until_parked();
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn invalid_regex_and_location_are_visible_without_editing_or_moving_cursor(
    cx: &mut TestAppContext,
) {
    let (workbench, vcx, directory) = mount("a中🚀b\r\nlast", cx);
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_editor_find_bar(true, window, cx);
            wb.editor_bars.search.regular_expression = true;
            set_query(wb, "[", window, cx);
            set_replacement(wb, "bad", window, cx);
            assert!(wb.editor_bars.search.error().is_some());
            assert!(wb.editor_bars.search.matches.is_empty());
            wb.editor_replace_all(window, cx);
            assert_eq!(
                wb.active_tab().unwrap().editor.snapshot_text(cx),
                "a中🚀b\r\nlast"
            );
        });
        window.draw(cx).clear(cx);
        workbench.update(cx, |wb, cx| {
            wb.open_goto_line_bar(window, cx);
            wb.editor_bars.goto_input.update(cx, |input, cx| {
                input.set_value("1:4".to_string(), window, cx)
            });
            wb.submit_goto_line(window, cx);
            assert_eq!(
                wb.active_tab().unwrap().editor.selected_byte_range(cx),
                8..8
            );
            assert!(!wb.editor_bars.goto_open);
            wb.open_goto_line_bar(window, cx);
            wb.editor_bars.goto_input.update(cx, |input, cx| {
                input.set_value("2:bad".to_string(), window, cx)
            });
            wb.submit_goto_line(window, cx);
            assert!(wb.editor_bars.goto_open);
            assert!(wb.editor_bars.goto_invalid);
            assert_eq!(
                wb.active_tab().unwrap().editor.selected_byte_range(cx),
                8..8
            );
        });
        window.draw(cx).clear(cx);
    });
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn zero_width_current_replacement_advances_even_when_text_is_unchanged(cx: &mut TestAppContext) {
    let (workbench, vcx, directory) = mount("a\nb", cx);
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_editor_find_bar(true, window, cx);
            wb.editor_bars.search.regular_expression = true;
            set_query(wb, "^", window, cx);
            set_replacement(wb, "", window, cx);
            assert_eq!(wb.editor_bars.search.matches, vec![0..0, 2..2]);
            wb.editor_replace_current(window, cx);
        });
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            assert_eq!(wb.editor_bars.search.current, Some(1));
            assert_eq!(
                wb.active_tab().unwrap().editor.selected_byte_range(cx),
                2..2
            );
            set_replacement(wb, ">", window, cx);
            wb.editor_replace_all(window, cx);
            assert_eq!(wb.active_tab().unwrap().editor.snapshot_text(cx), ">a\n>b");
        });
    });
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn match_limit_clears_stale_results_without_selection_or_replacement_and_recovers(
    cx: &mut TestAppContext,
) {
    let (workbench, vcx, directory) = mount("a a", cx);
    let dense = "a".repeat(2 * 1024 * 1024);
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_editor_find_bar(true, window, cx);
            set_query(wb, "a", window, cx);
            set_replacement(wb, "changed", window, cx);
        });
    });
    // GPUI activates new observers after the update that opens the find bar.
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            let decorations = wb.editor_bars.search.decorations.clone().unwrap();
            assert!(!decorations.get_ranges(cx).is_empty());
            let editor = wb.active_tab().unwrap().editor.entity().clone();
            let original = vec![(1..3, true), (5..7, false)];
            editor.update(cx, |state, cx| {
                state.set_value(dense.clone(), window, cx);
                state.set_selections(original.clone(), cx);
            });
            wb.sync_editor_find_query(cx);
            assert!(wb.editor_bars.search.too_many_matches());
            assert!(wb.editor_bars.search.query.error.is_none());
            assert!(wb.editor_bars.search.matches.is_empty());
            assert!(wb.editor_bars.search.current.is_none());
            assert!(wb.editor_bars.search.lines.rows.is_empty());
            assert!(decorations.get_ranges(cx).is_empty());
            assert_eq!(
                wb.editor_bars.search.error(),
                Some(
                    pinara_core::tr!(
                        "panels.editor_bars.too_many_matches",
                        limit = query::MAX_MATCHES
                    )
                    .as_str()
                )
            );
            wb.editor_find_next(window, cx);
            wb.editor_find_previous(window, cx);
            wb.editor_find_select_all(window, cx);
            wb.editor_replace_current(window, cx);
            wb.editor_replace_all(window, cx);
            assert_eq!(editor.read(cx).selections(), original);
            assert_eq!(editor.read(cx).text().to_string(), dense);

            wb.editor_find_toggle_selection(cx);
            assert!(wb.editor_bars.search.error().is_none());
            assert_eq!(wb.editor_bars.search.matches, vec![1..2, 2..3]);
            assert!(!decorations.get_ranges(cx).is_empty());
            wb.editor_find_toggle_selection(cx);
            assert!(wb.editor_bars.search.too_many_matches());
            assert!(decorations.get_ranges(cx).is_empty());

            wb.editor_bars.search.regular_expression = true;
            set_query(wb, "^a", window, cx);
            assert!(wb.editor_bars.search.error().is_none());
            assert_eq!(wb.editor_bars.search.matches, vec![0..1]);
            set_query(wb, "[", window, cx);
            assert!(!wb.editor_bars.search.too_many_matches());
            assert!(wb.editor_bars.search.query.error.is_some());
            assert!(decorations.get_ranges(cx).is_empty());
            set_query(wb, "a", window, cx);
            assert!(wb.editor_bars.search.too_many_matches());
            editor.update(cx, |state, cx| {
                state.set_value("灯🚀a".to_string(), window, cx);
            });
        });
    });
    vcx.run_until_parked();
    workbench.read_with(vcx, |wb, cx| {
        let search = &wb.editor_bars.search;
        assert!(search.error().is_none());
        assert_eq!(search.matches, vec![7..8]);
        assert_eq!(search.current, Some(0));
        assert!(
            search
                .decorations
                .as_ref()
                .unwrap()
                .get_ranges(cx)
                .iter()
                .all(|range| *range == (7..8))
        );
        assert_eq!(wb.active_tab().unwrap().editor.snapshot_text(cx), "灯🚀a");
    });
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn load_text_refreshes_match_limit_without_edit_events(cx: &mut TestAppContext) {
    let (workbench, vcx, directory) = mount("a", cx);
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_editor_find_bar(false, window, cx);
            set_query(wb, "a", window, cx);
        });
    });
    vcx.run_until_parked();
    for (text, limited, expected) in [
        ("a".repeat(query::MAX_MATCHES + 1), true, vec![]),
        (
            "灯🚀a".to_string(),
            false,
            std::iter::once(7..8).collect::<Vec<_>>(),
        ),
    ] {
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.active_tab_mut()
                    .unwrap()
                    .editor
                    .load_text(text.clone(), None, window, cx);
            });
        });
        vcx.run_until_parked();
        workbench.read_with(vcx, |wb, cx| {
            let search = &wb.editor_bars.search;
            assert_eq!(search.too_many_matches(), limited);
            assert_eq!(search.matches, expected);
            assert_eq!(search.current, (!limited).then_some(0));
            assert_eq!(
                search
                    .decorations
                    .as_ref()
                    .unwrap()
                    .get_ranges(cx)
                    .is_empty(),
                limited
            );
            assert_eq!(wb.active_tab().unwrap().editor.snapshot_text(cx), text);
        });
    }
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn select_all_limit_preserves_reversed_selections_and_accepts_exact_limit(cx: &mut TestAppContext) {
    let text = "灯 ".repeat(MAX_SELECTIONS + 1);
    let (workbench, vcx, directory) = mount(&text, cx);
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_editor_find_bar(false, window, cx);
            set_query(wb, "absent", window, cx);
            let editor = wb.active_tab().unwrap().editor.entity().clone();
            let original = vec![(4..7, true), (12..15, false)];
            editor.update(cx, |state, cx| state.set_selections(original.clone(), cx));
            // Exercise the command before the input-change subscription refreshes the query.
            wb.editor_bars.find_input.update(cx, |input, cx| {
                input.set_value("灯".to_string(), window, cx);
            });
            wb.editor_find_select_all(window, cx);
            assert_eq!(wb.editor_bars.search.matches.len(), MAX_SELECTIONS + 1);
            assert_eq!(editor.read(cx).selections(), original);
            assert_eq!(editor.read(cx).text().to_string(), text);
            assert_eq!(
                wb.status_notice,
                pinara_core::tr!(
                    "panels.editor_bars.too_many_selections",
                    limit = MAX_SELECTIONS
                )
            );

            editor.update(cx, |state, cx| {
                state.set_value("灯 ".repeat(MAX_SELECTIONS), window, cx);
            });
            wb.editor_find_select_all(window, cx);
            let selections = editor.read(cx).selections();
            assert_eq!(selections.len(), MAX_SELECTIONS);
            assert_eq!(selections.first(), Some(&(0..3, false)));
            assert_eq!(
                selections.last(),
                Some(&((MAX_SELECTIONS - 1) * 4..MAX_SELECTIONS * 4 - 1, false))
            );
        });
    });
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn zero_width_select_all_limit_counts_carets_and_keeps_unicode_boundaries(cx: &mut TestAppContext) {
    let (workbench, vcx, directory) = mount(&"灯".repeat(MAX_SELECTIONS), cx);
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_editor_find_bar(false, window, cx);
            wb.editor_bars.search.regular_expression = true;
            set_query(wb, "(?:)", window, cx);
            let editor = wb.active_tab().unwrap().editor.entity().clone();
            editor.update(cx, |state, cx| state.set_selected_range(3..6, cx));
            wb.editor_find_select_all(window, cx);
            assert_eq!(editor.read(cx).selections(), vec![(3..6, false)]);
            assert_eq!(wb.editor_bars.search.matches.len(), MAX_SELECTIONS + 1);
            editor.update(cx, |state, cx| {
                state.set_value("灯".repeat(MAX_SELECTIONS - 1), window, cx);
            });
            wb.editor_find_select_all(window, cx);
            let state = editor.read(cx);
            let selections = state.selections();
            assert_eq!(selections.len(), MAX_SELECTIONS);
            assert!(
                selections
                    .iter()
                    .all(|(range, _)| range.is_empty() && range.start % 3 == 0)
            );
            assert_eq!(
                selections.last(),
                Some(&((MAX_SELECTIONS - 1) * 3..(MAX_SELECTIONS - 1) * 3, false))
            );
        });
    });
    finish(workbench, vcx, directory);
}
