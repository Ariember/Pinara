use std::path::PathBuf;

use gpui_kit::base::input::Escape;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{Entity, EntityInputHandler as _, TestAppContext, VisualTestContext};
use pinara_core::{ColumnUnit, WorkspaceEpoch};
use pinara_engine::EngineRuntime;

use crate::app::tests::pump_until;
use crate::workbench::WorkbenchConfig;

use super::super::{PinaraWorkbench, QuickOpen, Target};
use super::TestDirectory;

fn setup<'a>(
    cx: &'a mut TestAppContext,
    root: &TestDirectory,
    file: Option<PathBuf>,
) -> (Entity<PinaraWorkbench>, &'a mut VisualTestContext) {
    cx.background_executor.allow_parking();
    root.file(
        ".test-config/settings.toml",
        "show_bottom_panel_on_startup = false\n",
    );
    cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        crate::app::bind_shortcuts(cx);
        PinaraWorkbench::new_with_config(
            EngineRuntime::new().unwrap(),
            Some(root.0.clone()),
            file,
            WorkbenchConfig {
                config_dir: Some(root.0.join(".test-config")),
                auto_probe_tools_on_startup: false,
                ..WorkbenchConfig::default()
            },
            window,
            cx,
        )
    })
}

fn wait_ready(wb: &Entity<PinaraWorkbench>, cx: &mut VisualTestContext) {
    pump_until(cx, 600, |cx| {
        wb.read_with(cx, |wb, _| {
            wb.workspace.is_some() && wb.settings_ui.config_loaded
        })
    });
}

fn wait_results(wb: &Entity<PinaraWorkbench>, cx: &mut VisualTestContext) {
    pump_until(cx, 600, |cx| {
        wb.read_with(cx, |wb, _| {
            !wb.quick_open.source_loading && !wb.quick_open.filtering
        })
    });
}

#[gpui_kit::test]
fn quick_open_enters_an_unexpanded_file_at_a_unicode_column(cx: &mut TestAppContext) {
    let root = TestDirectory::new("ui-files");
    let path = root.file("Core/Nested/电机.c", "int header;\n中🙂xy\nint tail;\n");
    root.file("target/电机.c", "ignored\n");
    let (wb, vcx) = setup(cx, &root, None);
    wait_ready(&wb, vcx);
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            assert!(!wb.tree_row_meta.values().any(|entry| entry.path == path));
            wb.open_quick_open("电机.c:2:4", window, cx);
        });
    });
    wait_results(&wb, vcx);
    wb.read_with(vcx, |wb, _| {
        assert_eq!(wb.quick_open.results.len(), 1);
        let candidate = &wb.quick_open.candidates[wb.quick_open.results[0]];
        assert!(matches!(&candidate.target, Target::File(found) if found == &path));
    });
    VisualTestContext::update(vcx, |window, cx| window.render_frame(cx));
    vcx.simulate_keystrokes("enter");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |wb, _| wb.active_tab_path() == Some(path.as_path()))
    });
    wb.read_with(vcx, |wb, cx| {
        assert!(!wb.quick_open.open);
        let tab = wb.active_tab().unwrap();
        let position = tab.editor.cursor_position(cx);
        assert_eq!((position.line, position.character), (1, 3));
        assert_eq!(
            tab.editor.snapshot_text(cx),
            "int header;\n中🙂xy\nint tail;\n"
        );
        assert!(!tab.meta.is_dirty());
    });
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        "int header;\n中🙂xy\nint tail;\n"
    );
}

#[gpui_kit::test]
fn quick_open_tabs_keyboard_mouse_and_ime_preserve_unsaved_readonly_buffers(
    cx: &mut TestAppContext,
) {
    let root = TestDirectory::new("ui-tabs");
    let path = root.file("main.c", "int main(void) {}\n");
    let (wb, vcx) = setup(cx, &root, Some(path.clone()));
    wait_ready(&wb, vcx);
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |wb, _| wb.active_tab().is_some())
    });
    let untitled = VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let id = wb.new_untitled_tab(window, cx);
            let tab = wb.tabs.get_mut(&id).unwrap();
            tab.editor.entity().update(cx, |state, cx| {
                state.replace_text_in_range(None, "未保存🙂\n", window, cx)
            });
            tab.editor.set_manual_readonly(true, cx);
            wb.open_quick_open("#", window, cx);
            id
        })
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| window.render_frame(cx));
    vcx.simulate_keystrokes("down enter");
    wb.read_with(vcx, |wb, cx| {
        assert_eq!(wb.active_tab_path(), Some(path.as_path()));
        let tab = &wb.tabs[&untitled];
        assert_eq!(tab.editor.snapshot_text(cx), "未保存🙂\n");
        assert!(tab.editor.is_manual_readonly());
        assert!(tab.meta.is_dirty());
    });
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| wb.open_quick_open("# Untitled", window, cx));
        window.render_frame(cx);
        window.click("quick-open-result-0", cx);
    });
    assert_eq!(
        wb.read_with(vcx, |wb, _| wb.tab_strip.active_id()),
        Some(untitled)
    );
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.open_quick_open(">", window, cx);
            let input = wb.quick_open.input.clone().unwrap();
            input.update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "pinyin", None, window, cx)
            });
            assert!(wb.quick_open.composing(cx));
            wb.accept_quick_open(window, cx);
            assert!(wb.quick_open.open);
            assert!(wb.dismiss_quick_open(window, cx));
            assert!(wb.quick_open.open);
            input.update(cx, |state, cx| {
                state.replace_text_in_range(None, "中文", window, cx)
            });
        });
        window.render_frame(cx);
        window.dispatch_action(Box::new(Escape), cx);
    });
    wb.read_with(vcx, |wb, cx| {
        assert!(!wb.quick_open.open);
        assert_eq!(wb.tabs[&untitled].editor.snapshot_text(cx), "未保存🙂\n");
        assert!(wb.tabs[&untitled].editor.is_manual_readonly());
    });
}

#[gpui_kit::test]
fn quick_open_symbols_refresh_changed_documents_before_navigation(cx: &mut TestAppContext) {
    let root = TestDirectory::new("ui-symbols");
    let path = root.file(
        "motor.c",
        "int motor(void) {\n    return 1;\n}\nint main(void) { return motor(); }\n",
    );
    let (wb, vcx) = setup(cx, &root, Some(path));
    wait_ready(&wb, vcx);
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |wb, _| wb.active_tab().is_some())
    });
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| wb.open_quick_open("@motor", window, cx))
    });
    wait_results(&wb, vcx);
    assert_eq!(wb.read_with(vcx, |wb, _| wb.quick_open.results.len()), 1);
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.active_tab()
                .unwrap()
                .editor
                .entity()
                .update(cx, |state, cx| {
                    state.replace_text_in_range(Some(0..0), "// shifted\n", window, cx);
                });
        });
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.accept_quick_open(window, cx);
            assert!(wb.quick_open.open);
        })
    });
    wait_results(&wb, vcx);
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.active_tab_mut()
                .unwrap()
                .editor
                .set_manual_readonly(true, cx)
        });
        window.render_frame(cx);
        window.click("quick-open-result-0", cx);
    });
    wb.read_with(vcx, |wb, cx| {
        let tab = wb.active_tab().unwrap();
        assert_eq!(tab.editor.cursor_position(cx).line, 1);
        assert!(tab.editor.is_manual_readonly());
        assert!(tab.editor.snapshot_text(cx).starts_with("// shifted\n"));
    });
}

#[gpui_kit::test]
fn quick_open_history_reopens_files_and_rolls_back_failed_reopening(cx: &mut TestAppContext) {
    let root = TestDirectory::new("ui-history");
    let a = root.file("a.c", "first\n中🙂xy\nlast\n");
    let b = root.file("b.c", "one\ntwo\nthree\n");
    let (wb, vcx) = setup(cx, &root, Some(a.clone()));
    wait_ready(&wb, vcx);
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |wb, _| wb.active_tab().is_some())
    });
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.active_tab().unwrap().editor.jump_to_line_column(
                2,
                Some(4),
                ColumnUnit::Char,
                window,
                cx,
            );
            wb.open_path(b.clone(), window, cx);
        })
    });
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |wb, _| wb.active_tab_path() == Some(b.as_path()))
    });
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.active_tab().unwrap().editor.jump_to_line_column(
                3,
                Some(2),
                ColumnUnit::Char,
                window,
                cx,
            );
            wb.navigate_history(false, window, cx);
            let pos = wb.active_tab().unwrap().editor.cursor_position(cx);
            assert_eq!((pos.line, pos.character), (1, 3));
            wb.navigate_history(true, window, cx);
            let pos = wb.active_tab().unwrap().editor.cursor_position(cx);
            assert_eq!((pos.line, pos.character), (2, 1));
            let id = wb.tab_strip.find_by_path(&a).unwrap();
            wb.force_close_tab(id, window, cx);
            wb.navigate_history(false, window, cx);
        })
    });
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |wb, _| {
            wb.quick_open.replay.is_none() && wb.active_tab_path() == Some(a.as_path())
        })
    });
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let pos = wb.active_tab().unwrap().editor.cursor_position(cx);
            assert_eq!((pos.line, pos.character), (1, 3));
            wb.navigate_history(true, window, cx);
            let id = wb.tab_strip.find_by_path(&a).unwrap();
            wb.force_close_tab(id, window, cx);
        })
    });
    std::fs::remove_file(&a).unwrap();
    let before = wb.read_with(vcx, |wb, _| wb.quick_open.history.lengths());
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| wb.navigate_history(false, window, cx))
    });
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |wb, _| wb.quick_open.replay.is_none())
    });
    wb.read_with(vcx, |wb, _| {
        assert_eq!(wb.active_tab_path(), Some(b.as_path()));
        assert_eq!(wb.quick_open.history.lengths(), before);
        assert!(!wb.status_notice.is_empty());
    });
}

#[gpui_kit::test]
fn quick_open_cancels_workers_and_only_applies_the_latest_query(cx: &mut TestAppContext) {
    let root = TestDirectory::new("ui-generations");
    for index in 0..550 {
        root.file(&format!("alpha-{index}.c"), "int value;\n");
    }
    root.file("omega.c", "int last;\n");
    let (wb, vcx) = setup(cx, &root, None);
    wait_ready(&wb, vcx);
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.open_quick_open("", window, cx);
            let cancel = wb.quick_open.source_worker.as_ref().unwrap().cancel.clone();
            wb.close_quick_open(window, cx);
            assert!(cancel.is_cancelled());
            wb.open_quick_open("", window, cx);
        })
    });
    wait_results(&wb, vcx);
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let input = wb.quick_open.input.clone().unwrap();
            input.update(cx, |state, cx| state.set_value("alpha", window, cx));
            wb.refresh_quick_open_query(cx);
            let cancel = wb.quick_open.search_worker.as_ref().unwrap().cancel.clone();
            input.update(cx, |state, cx| state.set_value("omega", window, cx));
            wb.refresh_quick_open_query(cx);
            assert!(cancel.is_cancelled());
        })
    });
    wait_results(&wb, vcx);
    wb.read_with(vcx, |wb, _| {
        assert_eq!(wb.quick_open.results.len(), 1);
        assert_eq!(
            wb.quick_open.candidates[wb.quick_open.results[0]].label,
            "omega.c"
        );
    });
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.open_folder(root.0.join("missing"), window, cx);
            assert!(!wb.quick_open.open);
            assert!(wb.quick_open.source_worker.is_none());
            assert!(wb.quick_open.search_worker.is_none());
        })
    });
}

#[test]
fn quick_open_rejects_old_workspace_source_and_query_generations() {
    let mut state = QuickOpen {
        open: true,
        epoch: Some(WorkspaceEpoch(4)),
        source_generation: 7,
        search_generation: 9,
        ..QuickOpen::default()
    };
    assert!(state.accepts(WorkspaceEpoch(4), 7, Some(9)));
    assert!(!state.accepts(WorkspaceEpoch(3), 7, Some(9)));
    assert!(!state.accepts(WorkspaceEpoch(4), 6, Some(9)));
    assert!(!state.accepts(WorkspaceEpoch(4), 7, Some(8)));
    state.open = false;
    assert!(!state.accepts(WorkspaceEpoch(4), 7, Some(9)));
}

#[gpui_kit::test]
fn quick_open_language_selection_and_auto_preserve_readonly_unicode_documents(
    cx: &mut TestAppContext,
) {
    let root = TestDirectory::new("ui-languages");
    let path = root.file("main.c", "// 中文🙂\nint main(void) {}\n");
    let (wb, vcx) = setup(cx, &root, Some(path));
    wait_ready(&wb, vcx);
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |wb, _| wb.active_tab().is_some())
    });
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.active_tab_mut().unwrap().editor.set_manual_readonly(true, cx);
            wb.open_quick_open("%", window, cx);
            assert_eq!(wb.quick_open.candidates.len(), crate::editor::ALL_LANGUAGES.len() + 1);
            for spec in crate::editor::ALL_LANGUAGES {
                assert!(wb.quick_open.candidates.iter().any(|candidate| matches!(candidate.target, Target::Language { id: Some(id), .. } if id == spec.id)));
            }
            wb.open_quick_open("% rust", window, cx);
            assert_eq!(wb.quick_open.results.len(), 1);
        });
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| window.render_frame(cx));
    vcx.simulate_keystrokes("enter");
    wb.read_with(vcx, |wb, cx| {
        let tab = wb.active_tab().unwrap();
        assert_eq!(tab.editor.language_id(), "rust");
        assert!(!tab.editor.is_language_auto());
        assert!(tab.editor.is_manual_readonly());
        assert_eq!(
            tab.editor.snapshot_text(cx),
            "// 中文🙂\nint main(void) {}\n"
        );
        assert!(!tab.meta.is_dirty());
        assert_eq!(wb.quick_open.history.lengths(), (0, 0));
    });
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| wb.open_quick_open("% auto", window, cx));
        window.render_frame(cx);
        window.click("quick-open-result-0", cx);
    });
    wb.read_with(vcx, |wb, cx| {
        let tab = wb.active_tab().unwrap();
        assert_eq!(tab.editor.language_id(), "c");
        assert!(tab.editor.is_language_auto());
        assert!(tab.editor.is_manual_readonly());
        assert_eq!(
            tab.editor.snapshot_text(cx),
            "// 中文🙂\nint main(void) {}\n"
        );
    });
}

#[gpui_kit::test]
fn quick_open_languages_require_a_document_and_reject_a_changed_active_tab(
    cx: &mut TestAppContext,
) {
    let root = TestDirectory::new("ui-language-stale");
    let (wb, vcx) = setup(cx, &root, None);
    wait_ready(&wb, vcx);
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.open_quick_open("%", window, cx);
            assert!(wb.quick_open.results.is_empty());
            let first = wb.new_untitled_tab(window, cx);
            wb.open_quick_open("% Rust", window, cx);
            assert_eq!(wb.quick_open.results.len(), 1);
            let second = wb.new_untitled_tab(window, cx);
            let first_language = wb.tabs[&first].editor.language_id();
            let second_language = wb.tabs[&second].editor.language_id();
            wb.accept_quick_open(window, cx);
            assert_eq!(wb.tabs[&first].editor.language_id(), first_language);
            assert_eq!(wb.tabs[&second].editor.language_id(), second_language);
        });
    });
}
