use std::sync::atomic::{AtomicU64, Ordering};

use gpui_kit::{Entity, EntityInputHandler as _, TestAppContext, VisualTestContext};
use pinara_core::{ColumnUnit, TextEncoding};
use pinara_engine::EngineRuntime;

use crate::app::tests::pump_until;
use crate::workbench::WorkbenchConfig;

use super::*;

mod placement;
mod save;

pub(super) struct Directory(pub(super) PathBuf);

impl Directory {
    pub(super) fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "pinara-session-ui-{}-{}-{}",
            std::process::id(),
            pinara_engine::persistence::current_unix_ms(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(path.join("config")).unwrap();
        std::fs::write(path.join("config/settings.toml"),
            "show_bottom_panel_on_startup = false\nlsp_auto_start = false\nrestore_editor_tabs = true\nremember_recent_files = true\n").unwrap();
        Self(path)
    }

    pub(super) fn file(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, "中🙂xy\nsecond\n").unwrap();
        path
    }

    fn store(&self) -> EditorSessionStore {
        EditorSessionStore::for_config_dir(Some(&self.0.join("config")))
    }

    fn save(&self, files: &[PathBuf]) -> EditorState {
        let state = EditorState {
            workspace: Some(self.0.clone()),
            tabs: files
                .iter()
                .map(|path| EditorTab {
                    path: path.clone(),
                    encoding: Some(TextEncoding::Utf8 { bom: false }),
                    readonly: false,
                    line: 0,
                    column: 2,
                })
                .collect(),
            active_path: files.first().cloned(),
            recent_files: files.to_vec(),
            recent_folders: vec![self.0.clone()],
            ..EditorState::default()
        };
        let runtime = EngineRuntime::new().unwrap();
        runtime
            .handle()
            .block_on(self.store().save(&runtime.handle(), &state))
            .unwrap();
        state
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) fn setup<'a>(
    cx: &'a mut TestAppContext,
    directory: &Directory,
    restore: bool,
) -> (Entity<PinaraWorkbench>, &'a mut VisualTestContext) {
    cx.background_executor.allow_parking();
    cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        crate::app::bind_shortcuts(cx);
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
        wb.start_editor_session(restore, None, window, cx);
        wb
    })
}

pub(super) fn ready(wb: &Entity<PinaraWorkbench>, cx: &mut VisualTestContext) {
    pump_until(cx, 600, |cx| {
        wb.read_with(cx, |wb, _| {
            wb.editor_session.loaded
                && wb.settings_ui.config_loaded
                && wb.workspace_root_ready_epoch == Some(wb.workspace_epoch)
        })
    });
}

fn advance(wb: &Entity<PinaraWorkbench>, cx: &mut VisualTestContext) {
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| wb.advance_editor_session(window, cx))
    });
}

#[gpui_kit::test]
fn restores_named_tabs_active_tab_and_unicode_cursor_from_disk(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let first = directory.file("主程序.c");
    let second = directory.file("helper.c");
    let mut saved = directory.save(&[first.clone(), second]);
    saved.tabs[0].readonly = true;
    let runtime = EngineRuntime::new().unwrap();
    runtime
        .handle()
        .block_on(directory.store().save(&runtime.handle(), &saved))
        .unwrap();
    let (wb, cx) = setup(cx, &directory, true);
    ready(&wb, cx);
    pump_until(cx, 600, |cx| {
        advance(&wb, cx);
        wb.read_with(cx, |wb, _| {
            wb.tabs.len() == 2 && wb.editor_session.restore.is_none()
        })
    });
    wb.read_with(cx, |wb, cx| {
        assert_eq!(
            FilePathKey::from_path(wb.active_tab_path().unwrap()),
            FilePathKey::from_path(&first)
        );
        assert!(wb.active_tab().unwrap().editor.is_manual_readonly());
        for tab in wb.tabs.values() {
            assert_eq!(tab.editor.snapshot_text(cx), "中🙂xy\nsecond\n");
            assert_eq!(tab.editor.cursor_position(cx).character, 2);
            assert!(!tab.meta.is_dirty());
        }
        assert_eq!(wb.settings_ui.config.workspace_trust_decisions.len(), 0);
    });
}

#[gpui_kit::test]
fn explicit_startup_suppresses_restore_and_empty_snapshot_keeps_previous_tabs(
    cx: &mut TestAppContext,
) {
    let directory = Directory::new();
    let saved = directory.save(&[directory.file("previous.c")]);
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    advance(&wb, cx);
    wb.update(cx, |wb, cx| {
        wb.persist_editor_session(cx);
        assert!(wb.tabs.is_empty());
        assert_eq!(wb.editor_session.state.tabs, saved.tabs);
    });
}

#[gpui_kit::test]
fn missing_file_does_not_stop_restoring_surviving_tabs(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let live = directory.file("live.c");
    directory.save(&[directory.0.join("missing.c"), live.clone()]);
    let (wb, cx) = setup(cx, &directory, true);
    ready(&wb, cx);
    pump_until(cx, 600, |cx| {
        advance(&wb, cx);
        wb.read_with(cx, |wb, _| {
            wb.editor_session.restore.is_none() && wb.tab_strip.find_by_path(&live).is_some()
        })
    });
    wb.read_with(cx, |wb, _| assert_eq!(wb.tabs.len(), 1));
    assert!(!directory.0.join("missing.c").exists());
}

#[gpui_kit::test]
fn user_edit_before_restore_preserves_buffer_and_untitled_is_never_persisted(
    cx: &mut TestAppContext,
) {
    let directory = Directory::new();
    directory.save(&[directory.file("previous.c")]);
    let (wb, cx) = setup(cx, &directory, true);
    let id = VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let id = wb.new_untitled_tab(window, cx);
            wb.tabs[&id].editor.entity().update(cx, |state, cx| {
                state.replace_text_in_range(None, "继续输入🙂", window, cx)
            });
            id
        })
    });
    ready(&wb, cx);
    advance(&wb, cx);
    wb.update(cx, |wb, cx| {
        wb.persist_editor_session(cx);
        assert_eq!(wb.tabs.len(), 1);
        assert_eq!(wb.tabs[&id].editor.snapshot_text(cx), "继续输入🙂");
        assert!(wb.editor_session.startup.is_none());
        assert!(
            wb.editor_session
                .state
                .tabs
                .iter()
                .all(|tab| tab.path.is_absolute())
        );
    });
}

#[gpui_kit::test]
fn disable_erases_only_changed_category(cx: &mut TestAppContext) {
    let directory = Directory::new();
    directory.save(&[directory.file("previous.c")]);
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    wb.update(cx, |wb, cx| {
        wb.persist_editor_session(cx);
        wb.settings_ui.config.remember_recent_files = false;
        wb.persist_editor_session(cx);
        assert!(wb.editor_session.state.recent_files.is_empty());
        assert!(!wb.editor_session.state.recent_folders.is_empty());
        assert!(!wb.editor_session.state.tabs.is_empty());
        wb.settings_ui.config.restore_editor_tabs = false;
        wb.persist_editor_session(cx);
        assert!(wb.editor_session.state.tabs.is_empty());
    });
}

#[gpui_kit::test]
fn initially_disabled_preferences_leave_existing_history_untouched(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let saved = directory.save(&[directory.file("previous.c")]);
    std::fs::write(directory.0.join("config/settings.toml"),
        "show_bottom_panel_on_startup = false\nlsp_auto_start = false\nrestore_editor_tabs = false\nremember_recent_files = false\nremember_recent_folders = false\n").unwrap();
    let (wb, cx) = setup(cx, &directory, true);
    ready(&wb, cx);
    advance(&wb, cx);
    wb.update(cx, |wb, cx| {
        wb.persist_editor_session(cx);
        assert_eq!(wb.editor_session.state, saved);
        assert!(wb.editor_session.pending_save.borrow().is_none());
    });
}

#[gpui_kit::test]
fn recent_missing_path_is_removed_and_clear_does_not_close_documents(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let missing = directory.0.join("missing.c");
    directory.save(&[missing]);
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.new_untitled_tab(window, cx);
            wb.open_recent(false, window, cx);
            wb.accept_recent(0, window, cx);
        })
    });
    pump_until(cx, 600, |cx| {
        wb.read_with(cx, |wb, _| wb.editor_session.state.recent_files.is_empty())
    });
    wb.update(cx, |wb, cx| {
        wb.clear_recent(true, cx);
        assert!(wb.editor_session.state.recent_folders.is_empty());
        assert_eq!(wb.tabs.len(), 1);
        assert!(wb.active_tab().unwrap().meta.is_untitled);
    });
}

#[gpui_kit::test]
fn corrupt_record_is_preserved_until_explicit_clear(cx: &mut TestAppContext) {
    let directory = Directory::new();
    std::fs::create_dir_all(directory.store().path().parent().unwrap()).unwrap();
    std::fs::write(directory.store().path(), b"broken").unwrap();
    let (wb, cx) = setup(cx, &directory, true);
    ready(&wb, cx);
    wb.update(cx, |wb, cx| {
        wb.persist_editor_session(cx);
        assert!(wb.editor_session.load_failed);
        assert!(wb.editor_session.startup.is_none());
        assert!(wb.editor_session.pending_save.borrow().is_none());
    });
    assert_eq!(std::fs::read(directory.store().path()).unwrap(), b"broken");
    wb.update(cx, |wb, cx| {
        wb.clear_recent(false, cx);
        assert!(!wb.editor_session.load_failed);
        assert!(wb.editor_session.pending_save.borrow().is_some());
    });
}

#[gpui_kit::test]
fn cursor_snapshots_do_not_copy_text_or_modify_editor_version(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let path = directory.file("main.c");
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| wb.open_path(path.clone(), window, cx))
    });
    pump_until(cx, 600, |cx| wb.read_with(cx, |wb, _| !wb.tabs.is_empty()));
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let tab = wb.active_tab().unwrap();
            let version = tab.meta.version;
            tab.editor
                .jump_to_line_column(1, Some(4), ColumnUnit::Char, window, cx);
            wb.persist_editor_session(cx);
            assert_eq!(wb.editor_session.state.tabs[0].column, 3);
            assert_eq!(wb.active_tab().unwrap().meta.version, version);
            let saved = wb.editor_session.persisted.clone();
            wb.persist_editor_session(cx);
            assert_eq!(wb.editor_session.persisted, saved);
        })
    });
}

#[gpui_kit::test]
fn snapshot_keeps_readonly_and_does_not_apply_unsaved_encoding_to_disk(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let path = directory.file("main.c");
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| wb.open_path(path.clone(), window, cx))
    });
    pump_until(cx, 600, |cx| wb.read_with(cx, |wb, _| !wb.tabs.is_empty()));
    wb.update(cx, |wb, cx| {
        let tab = wb.active_tab_mut().unwrap();
        tab.editor.set_manual_readonly(true, cx);
        tab.meta.encoding = TextEncoding::Gbk;
        tab.meta.mark_edited();
        wb.persist_editor_session(cx);
        assert!(wb.editor_session.state.tabs[0].readonly);
        assert_eq!(
            wb.editor_session.state.tabs[0].encoding,
            Some(TextEncoding::Utf8 { bom: false })
        );
    });
    assert_eq!(std::fs::read_to_string(path).unwrap(), "中🙂xy\nsecond\n");
}

#[gpui_kit::test]
fn manual_workspace_switch_does_not_reassign_old_tabs_to_the_new_project(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let path = directory.file("first.c");
    let other = directory.0.join("other");
    std::fs::create_dir(&other).unwrap();
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| wb.open_path(path.clone(), window, cx))
    });
    pump_until(cx, 600, |cx| wb.read_with(cx, |wb, _| !wb.tabs.is_empty()));
    let before = wb.update(cx, |wb, cx| {
        wb.persist_editor_session(cx);
        wb.editor_session.state.workspace.clone()
    });
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| wb.open_folder(other, window, cx))
    });
    ready(&wb, cx);
    wb.update(cx, |wb, cx| {
        wb.persist_editor_session(cx);
        assert_eq!(wb.editor_session.state.workspace, before);
        assert_eq!(wb.tabs.len(), 1);
    });
}

#[gpui_kit::test]
fn approved_close_waits_for_the_pending_session_write(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    let (tx, rx) = tokio::sync::oneshot::channel();
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.persist_editor_session(cx);
            *wb.editor_session.pending_save.borrow_mut() = Some(rx);
            assert!(wb.finish_editor_session_before_close(window, cx));
            assert!(wb.editor_session.closing_write);
            assert!(wb.finish_editor_session_before_close(window, cx));
        })
    });
    tx.send(Ok(PersistenceWriteOutcome::Written)).unwrap();
}

#[gpui_kit::test]
fn window_close_flushes_the_latest_cursor_to_the_real_state_file(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let path = directory.file("main.c");
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| wb.open_path(path.clone(), window, cx))
    });
    pump_until(cx, 600, |cx| wb.read_with(cx, |wb, _| !wb.tabs.is_empty()));
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.active_tab().unwrap().editor.jump_to_line_column(
                2,
                Some(4),
                ColumnUnit::Char,
                window,
                cx,
            );
            assert!(!wb.handle_window_should_close(window, cx));
            assert!(wb.editor_session.closing_write);
        })
    });
    pump_until(cx, 600, |cx| {
        wb.read_with(cx, |wb, _| !wb.editor_session.closing_write)
    });
    let runtime = EngineRuntime::new().unwrap();
    let state = runtime.handle().block_on(directory.store().load()).unwrap();
    assert_eq!(state.tabs.len(), 1);
    assert_eq!((state.tabs[0].line, state.tabs[0].column), (1, 3));
    assert_eq!(
        FilePathKey::from_path(state.active_path.as_ref().unwrap()),
        FilePathKey::from_path(&path)
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), "中🙂xy\nsecond\n");
}

#[gpui_kit::test]
fn edits_while_close_waits_still_require_the_existing_dirty_confirmation(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let path = directory.file("main.c");
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| wb.open_path(path.clone(), window, cx))
    });
    pump_until(cx, 600, |cx| wb.read_with(cx, |wb, _| !wb.tabs.is_empty()));
    let (tx, rx) = tokio::sync::oneshot::channel();
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.persist_editor_session(cx);
            *wb.editor_session.pending_save.borrow_mut() = Some(rx);
            assert!(!wb.handle_window_should_close(window, cx));
            wb.active_tab()
                .unwrap()
                .editor
                .entity()
                .update(cx, |state, cx| {
                    state.replace_text_in_range(None, "late edit", window, cx)
                });
        })
    });
    pump_until(cx, 600, |cx| {
        wb.read_with(cx, |wb, _| wb.tab_strip.has_dirty_tabs())
    });
    tx.send(Ok(PersistenceWriteOutcome::Written)).unwrap();
    pump_until(cx, 600, |cx| {
        wb.read_with(cx, |wb, _| wb.pending_close.is_some())
    });
    wb.read_with(cx, |wb, cx| {
        assert!(
            wb.active_tab()
                .unwrap()
                .editor
                .snapshot_text(cx)
                .contains("late edit")
        );
        assert!(wb.tab_strip.has_dirty_tabs());
    });
    assert_eq!(std::fs::read_to_string(path).unwrap(), "中🙂xy\nsecond\n");
}

#[gpui_kit::test]
fn recent_selection_opens_real_files_and_switches_folders(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let path = directory.file("recent.c");
    directory.save(std::slice::from_ref(&path));
    let folder = directory.0.join("second-project");
    std::fs::create_dir(&folder).unwrap();
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.open_recent(false, window, cx);
            wb.accept_recent(0, window, cx);
        })
    });
    pump_until(cx, 600, |cx| {
        wb.read_with(cx, |wb, _| wb.tab_strip.find_by_path(&path).is_some())
    });
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.editor_session.state.remember(folder.clone(), true);
            wb.open_recent(true, window, cx);
            wb.accept_recent(0, window, cx);
        })
    });
    pump_until(cx, 600, |cx| {
        wb.read_with(cx, |wb, _| {
            wb.workspace_root_path()
                .is_some_and(|root| FilePathKey::from_path(root) == FilePathKey::from_path(&folder))
        })
    });
    ready(&wb, cx);
    wb.read_with(cx, |wb, cx| {
        assert_eq!(wb.tabs.len(), 1);
        assert_eq!(
            wb.active_tab().unwrap().editor.snapshot_text(cx),
            "中🙂xy\nsecond\n"
        );
        assert!(wb.editor_session.recent.is_none());
    });
}

#[gpui_kit::test]
fn a_new_recent_selection_supersedes_an_older_metadata_result(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let first = directory.file("first.c");
    let second = directory.file("second.c");
    directory.save(&[first.clone(), second.clone()]);
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.open_recent(false, window, cx);
            wb.accept_recent(0, window, cx);
            wb.accept_recent(1, window, cx);
        })
    });
    pump_until(cx, 600, |cx| {
        wb.read_with(cx, |wb, _| wb.tab_strip.find_by_path(&second).is_some())
    });
    wb.read_with(cx, |wb, _| {
        assert!(wb.tab_strip.find_by_path(&first).is_none());
        assert_eq!(wb.tabs.len(), 1);
    });
}

#[gpui_kit::test]
fn explicitly_closing_the_last_named_tab_records_an_empty_session(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let path = directory.file("main.c");
    directory.save(std::slice::from_ref(&path));
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| wb.open_path(path.clone(), window, cx))
    });
    pump_until(cx, 600, |cx| wb.read_with(cx, |wb, _| !wb.tabs.is_empty()));
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.request_close_tab(wb.tab_strip.active_id().unwrap(), window, cx);
            wb.persist_editor_session(cx);
            assert!(wb.editor_session.state.tabs.is_empty());
            assert!(wb.editor_session.state.active_path.is_none());
            assert!(!wb.editor_session.state.recent_files.is_empty());
        })
    });
}

#[gpui_kit::test]
fn adding_a_folder_during_the_primary_scan_preserves_its_listing(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let primary = directory.0.join("firmware");
    let extra = directory.0.join("drivers");
    std::fs::create_dir(&primary).unwrap();
    std::fs::create_dir(&extra).unwrap();
    let source = extra.join("driver.c");
    std::fs::write(&source, "int driver;").unwrap();
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.open_folder(primary, window, cx);
            wb.add_folder_to_workspace(extra, window, cx);
        });
    });
    ready(&wb, cx);
    pump_until(cx, 600, |cx| {
        wb.read_with(cx, |wb, _| {
            let tree = wb.workspace.as_ref().unwrap();
            assert!(tree.has_extra_roots());
            tree.find_node(&FilePathKey::from_path(&source)).is_some()
        })
    });
}

#[gpui_kit::test]
fn recent_folder_management_extra_project_folders_and_close_workspace_preserve_open_tabs(
    cx: &mut TestAppContext,
) {
    let directory = Directory::new();
    let open_file = directory.file("active.c");
    let proj_two = directory.0.join("proj-two");
    let proj_three = directory.0.join("proj-three");
    let extra_lib = directory.0.join("shared-drivers");
    std::fs::create_dir(&proj_two).unwrap();
    std::fs::create_dir(&proj_three).unwrap();
    std::fs::create_dir(&extra_lib).unwrap();
    let extra_file = extra_lib.join("drv_spi.c");
    std::fs::write(&extra_file, "int spi_init(void) { return 0; }\n").unwrap();

    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);

    // Open a file and make an unsaved edit so switching / closing workspace must preserve it.
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.open_path(open_file.clone(), window, cx);
        });
    });
    pump_until(cx, 600, |cx| wb.read_with(cx, |wb, _| !wb.tabs.is_empty()));
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.active_tab()
                .unwrap()
                .editor
                .entity()
                .update(cx, |state, cx| {
                    state.replace_text_in_range(None, "unsaved buffer", window, cx);
                });
            wb.editor_session.state.remember(proj_two.clone(), true);
            wb.editor_session.state.remember(proj_three.clone(), true);
            // Single-item removal from recent list keeps other entries intact
            wb.remove_recent_path(true, &proj_three, cx);
        });
    });
    wb.read_with(cx, |wb, _| {
        assert!(
            !wb.recent_folder_paths()
                .iter()
                .any(|p| FilePathKey::from_path(p) == FilePathKey::from_path(&proj_three))
        );
        assert!(
            wb.recent_folder_paths()
                .iter()
                .any(|p| FilePathKey::from_path(p) == FilePathKey::from_path(&proj_two))
        );
    });

    // Filter recent folders in the "更多..." modal and switch to proj-two
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.open_recent(true, window, cx);
            let input = wb.editor_session.recent.as_ref().unwrap().input.clone();
            input.update(cx, |state, cx| {
                state.set_value("proj-two".to_string(), window, cx);
            });
        });
    });
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.accept_recent(0, window, cx);
        });
    });
    pump_until(cx, 600, |cx| {
        wb.read_with(cx, |wb, _| {
            wb.workspace_root_path().is_some_and(|root| {
                FilePathKey::from_path(root) == FilePathKey::from_path(&proj_two)
            })
        })
    });
    ready(&wb, cx);

    // Add an extra directory to the current project and wait for its async shallow scan
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.add_folder_to_workspace(extra_lib.clone(), window, cx);
        });
    });
    pump_until(cx, 600, |cx| {
        wb.read_with(cx, |wb, _| {
            wb.workspace
                .as_ref()
                .and_then(|ws| ws.find_node(&FilePathKey::from_path(&extra_lib)))
                .is_some_and(|node| {
                    matches!(
                        node.load_state,
                        pinara_core::DirectoryLoadState::Loaded { .. }
                    ) && node.children.iter().any(|c| c.name == "drv_spi.c")
                })
        })
    });

    // Root directories cannot be accidentally deleted via delete_tree_entry; removing detaches without disk deletion
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            assert!(wb.workspace.as_ref().unwrap().contains_path(&extra_file));
            wb.delete_tree_entry(extra_lib.clone(), window, cx);
            assert!(wb.pending_close.is_none());
            wb.remove_folder_from_workspace(&extra_lib, cx);
            assert!(!wb.workspace.as_ref().unwrap().has_extra_roots());
        });
    });
    assert!(extra_file.exists());

    // Closing workspace clears workspace state while preserving open tabs and unsaved edits
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.close_workspace(window, cx);
        });
    });
    wb.read_with(cx, |wb, cx| {
        assert!(wb.workspace.is_none());
        assert_eq!(wb.tabs.len(), 1);
        assert!(
            wb.active_tab()
                .unwrap()
                .editor
                .snapshot_text(cx)
                .contains("unsaved buffer")
        );
    });
}
