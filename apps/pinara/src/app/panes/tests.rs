use super::*;
use crate::app::tests::{pump_until, unique_test_dir};
use gpui_kit::component::input::{Redo, Undo};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{EntityInputHandler as _, TestAppContext, VisualTestContext};

mod preview;

#[test]
fn pane_commands_expose_unique_stable_ids_and_recent_shortcuts() {
    let ids: HashSet<_> = PaneCommand::ALL
        .iter()
        .map(|command| command.id())
        .collect();
    assert_eq!(ids.len(), PaneCommand::ALL.len());
    assert!(ids.iter().all(|id| id.starts_with("workbench.panes.")));
    assert_eq!(PaneCommand::NextTab.id(), "workbench.panes.next_tab");
    assert_eq!(PaneCommand::RecentNext.key(), Some("ctrl-tab"));
    assert_eq!(PaneCommand::RecentPrevious.key(), Some("ctrl-shift-tab"));
}

#[test]
fn pane_mru_cycles_all_tabs_stably_and_commits_on_release() {
    let mut model = PaneModel::default();
    model.sync(&ids(&[1, 2, 3, 4]), Some(DocumentId(1)));
    model.activate(DocumentId(2));
    model.split(DocumentId(3), SplitDirection::Right);
    model.activate(DocumentId(4));
    assert_eq!(model.recent, VecDeque::from(ids(&[4, 3, 2, 1])));
    for expected in [3, 2, 1, 4] {
        let next = model.cycle_recent(false).unwrap();
        assert_eq!(next, DocumentId(expected));
        model.activate(next);
        model.sync(&ids(&[1, 2, 3, 4]), Some(next));
    }
    let previous = model.cycle_recent(true).unwrap();
    assert_eq!(previous, DocumentId(1));
    model.activate(previous);
    model.finish_recent_cycle();
    assert_eq!(model.recent, VecDeque::from(ids(&[1, 4, 3, 2])));
    model.remove(DocumentId(4));
    assert_eq!(model.cycle_recent(false), Some(DocumentId(3)));
    model.sync(&[], None);
    assert_eq!(model.cycle_recent(false), None);
}

#[gpui_kit::test]
fn panes_recent_switching_across_groups_commits_when_control_is_released(cx: &mut TestAppContext) {
    let (wb, vcx, dir) = workbench(cx, "panes-mru-key");
    let opened = VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let opened: Vec<_> = (0..3).map(|_| wb.new_untitled_tab(window, cx)).collect();
            wb.activate_tab(opened[0], window, cx);
            PaneCommand::SplitRight.run(wb, window, cx);
            wb.activate_tab(opened[1], window, cx);
            opened
        })
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        wb.update(cx, |wb, cx| {
            PaneCommand::RecentNext.run(wb, window, cx);
            assert_eq!(wb.active_tab_id(), Some(opened[0]));
            PaneCommand::RecentNext.run(wb, window, cx);
            assert_eq!(wb.active_tab_id(), Some(opened[2]));
            PaneCommand::RecentPrevious.run(wb, window, cx);
            assert_eq!(wb.active_tab_id(), Some(opened[0]));
        });
    });
    vcx.run_until_parked();
    vcx.simulate_modifiers_change(gpui_kit::Modifiers::default());
    wb.read_with(vcx, |wb, _| {
        assert_eq!(wb.panes.model.recent.front(), Some(&opened[0]))
    });
    let _ = std::fs::remove_dir_all(dir);
}

fn ids(values: &[u64]) -> Vec<DocumentId> {
    values.iter().copied().map(DocumentId).collect()
}

#[test]
fn pane_model_moves_unique_documents_through_nested_splits_and_merge() {
    let mut model = PaneModel::default();
    model.sync(&ids(&[1, 2, 3]), Some(DocumentId(1)));
    assert!(model.split(DocumentId(1), SplitDirection::Right));
    assert_eq!(model.groups[0].tabs, ids(&[2, 3]));
    assert_eq!(model.active(), Some(DocumentId(1)));
    model.activate(DocumentId(2));
    assert!(model.split(DocumentId(2), SplitDirection::Down));
    assert_eq!(model.groups.len(), 3);
    assert_eq!(model.all_tabs().len(), 3);
    assert_eq!(
        model.all_tabs().into_iter().collect::<HashSet<_>>().len(),
        3
    );
    assert_eq!(model.cycle_pane(false), Some(DocumentId(1)));
    model.merge_all();
    assert_eq!(model.groups.len(), 1);
    assert_eq!(model.active(), Some(DocumentId(2)));
    assert_eq!(model.all_tabs(), ids(&[3, 2, 1]));
}

#[test]
fn pane_model_rejects_invalid_targets_without_losing_tabs() {
    let mut model = PaneModel::default();
    model.sync(&ids(&[1]), Some(DocumentId(1)));
    assert!(!model.split(DocumentId(1), SplitDirection::Right));
    assert!(!model.split(DocumentId(99), SplitDirection::Down));
    assert!(!model.move_tab(DocumentId(1), 999, None));
    assert!(!model.move_tab(DocumentId(1), 0, Some(DocumentId(99))));
    assert!(!model.activate(DocumentId(99)));
    assert_eq!(model.all_tabs(), ids(&[1]));
    assert_eq!(model.active(), Some(DocumentId(1)));
}

#[test]
fn pane_model_reorders_with_pin_boundary_and_collapses_empty_panes() {
    let mut model = PaneModel::default();
    model.sync(&ids(&[1, 2, 3, 4]), Some(DocumentId(1)));
    model.toggle_pin(DocumentId(3));
    assert_eq!(model.all_tabs(), ids(&[3, 1, 2, 4]));
    assert!(model.move_tab(DocumentId(4), 0, Some(DocumentId(3))));
    assert_eq!(model.all_tabs(), ids(&[3, 4, 1, 2]));
    assert!(model.move_tab(DocumentId(3), 0, None));
    assert_eq!(model.all_tabs(), ids(&[3, 4, 1, 2]));
    assert!(model.split(DocumentId(2), SplitDirection::Down));
    let source = model.owner(DocumentId(2)).unwrap();
    assert!(model.move_tab(DocumentId(2), 0, Some(DocumentId(1))));
    assert!(model.group(source).is_none());
    assert_eq!(model.groups.len(), 1);
    assert_eq!(model.root, PaneNode::Leaf(0));
    assert_eq!(model.active(), Some(DocumentId(2)));
    assert_eq!(model.all_tabs(), ids(&[3, 4, 2, 1]));
}

#[test]
fn pane_model_close_keeps_local_fallback_and_synchronizes_external_opens() {
    let mut model = PaneModel::default();
    model.sync(&ids(&[1, 2, 3]), Some(DocumentId(2)));
    model.split(DocumentId(2), SplitDirection::Right);
    let right = model.focused;
    model.sync(&ids(&[1, 2, 3, 4]), Some(DocumentId(4)));
    assert_eq!(model.owner(DocumentId(4)), Some(right));
    assert_eq!(model.remove(DocumentId(4)), Some(DocumentId(2)));
    assert_eq!(model.remove(DocumentId(2)), Some(DocumentId(3)));
    assert_eq!(model.groups.len(), 1);
    model.sync(&[], None);
    assert!(model.all_tabs().is_empty());
    assert!(model.active().is_none());
    assert!(model.recent.is_empty());
}

fn workbench<'a>(
    cx: &'a mut TestAppContext,
    tag: &str,
) -> (Entity<PinaraWorkbench>, &'a mut VisualTestContext, PathBuf) {
    cx.background_executor.allow_parking();
    let dir = unique_test_dir(tag);
    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        PinaraWorkbench::new_with_config(
            EngineRuntime::new().unwrap(),
            None,
            None,
            WorkbenchConfig {
                config_dir: Some(dir.join("config")),
                artifact_cache_dir: Some(dir.join("artifacts")),
                auto_probe_tools_on_startup: false,
                ..Default::default()
            },
            window,
            cx,
        )
    });
    pump_until(vcx, 100, |cx| {
        wb.read_with(cx, |wb, _| wb.settings_ui.config_loaded)
    });
    wb.update(vcx, |wb, _| {
        wb.settings_ui.config.auto_save = AutoSaveMode::Off;
        wb.settings_ui.config.format_on_save = false;
        wb.settings_ui.config.confirm_close_dirty = true;
    });
    (wb, vcx, dir)
}

#[gpui_kit::test]
fn panes_keep_the_editor_and_undo_history_when_moving_dirty_unicode_documents(
    cx: &mut TestAppContext,
) {
    let (wb, vcx, dir) = workbench(cx, "panes-identity");
    let (first, second, editor_id) = VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let first = wb.new_untitled_tab(window, cx);
            wb.tabs[&first]
                .editor
                .replace_selected_text("中🙂\n".into(), window, cx);
            let editor_id = wb.tabs[&first].editor.entity().entity_id();
            let second = wb.new_untitled_tab(window, cx);
            wb.activate_tab(first, window, cx);
            PaneCommand::SplitRight.run(wb, window, cx);
            (first, second, editor_id)
        })
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        wb.update(cx, |wb, cx| {
            assert_eq!(wb.tabs.len(), 2);
            assert_eq!(wb.panes.model.groups.len(), 2);
            assert_eq!(wb.tabs[&first].editor.entity().entity_id(), editor_id);
            assert!(wb.tabs[&first].meta.is_dirty());
            PaneCommand::PreviousPane.run(wb, window, cx);
            assert_eq!(wb.active_tab_id(), Some(second));
            PaneCommand::NextPane.run(wb, window, cx);
            assert_eq!(wb.active_tab_id(), Some(first));
        });
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        window.dispatch_action(Box::new(Undo), cx);
    });
    vcx.run_until_parked();
    assert_eq!(
        wb.read_with(vcx, |wb, cx| wb.tabs[&first].editor.snapshot_text(cx)),
        ""
    );
    VisualTestContext::update(vcx, |window, cx| window.dispatch_action(Box::new(Redo), cx));
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            assert_eq!(wb.tabs[&first].editor.snapshot_text(cx), "中🙂\n");
            wb.request_close_tab(first, window, cx);
            assert!(wb.has_pending_close());
            assert!(wb.tabs.contains_key(&first));
            wb.cancel_pending_close(cx);
            PaneCommand::MergeAll.run(wb, window, cx);
            assert_eq!(wb.panes.model.groups.len(), 1);
            assert_eq!(wb.tabs[&first].editor.entity().entity_id(), editor_id);
            assert_eq!(wb.tabs[&second].editor.snapshot_text(cx), "");
        });
        window.draw(cx).clear(cx);
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn panes_limit_evicts_least_recent_clean_tabs_and_retains_dirty_pinned_and_visible_tabs(
    cx: &mut TestAppContext,
) {
    let (wb, vcx, dir) = workbench(cx, "panes-limit");
    let opened = VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let opened: Vec<_> = (0..5).map(|_| wb.new_untitled_tab(window, cx)).collect();
            wb.tabs[&opened[0]]
                .editor
                .replace_selected_text("unsaved".into(), window, cx);
            wb.toggle_pane_tab_pin(opened[1], cx);
            opened
        })
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.settings_ui.config.max_tabs = 4;
            wb.trim_pane_tabs(window, cx);
            assert!(!wb.tabs.contains_key(&opened[2]));
            assert!(wb.tabs.contains_key(&opened[3]));
            wb.settings_ui.config.max_tabs = 2;
            wb.trim_pane_tabs(window, cx);
            assert!(!wb.tabs.contains_key(&opened[3]));
            assert_eq!(wb.tabs.len(), 3);
            assert!(wb.tabs[&opened[0]].meta.is_dirty());
            assert!(wb.panes.model.pinned.contains(&opened[1]));
            assert_eq!(wb.active_tab_id(), Some(opened[4]));
            wb.close_pane_tabs(PaneCommand::CloseOthers, opened[4], window, cx);
            assert!(wb.tabs.contains_key(&opened[1]));
            assert!(wb.tabs.contains_key(&opened[0]));
            assert!(wb.has_pending_close());
            wb.cancel_pending_close(cx);
            wb.settings_ui.config.max_tabs = 0;
            wb.new_untitled_tab(window, cx);
            wb.trim_pane_tabs(window, cx);
            assert_eq!(wb.tabs.len(), 4);
        });
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn panes_render_real_disk_readonly_and_preserve_the_file_when_typing(cx: &mut TestAppContext) {
    let (wb, vcx, dir) = workbench(cx, "panes-readonly");
    let path = dir.join("readonly.c");
    std::fs::write(&path, "/* readonly 中文 */\n").unwrap();
    let original = std::fs::metadata(&path).unwrap().permissions();
    let mut permissions = original.clone();
    permissions.set_readonly(true);
    std::fs::set_permissions(&path, permissions).unwrap();
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| wb.open_path(path.clone(), window, cx))
    });
    pump_until(vcx, 100, |cx| wb.read_with(cx, |wb, _| wb.tabs.len() == 1));
    let doc_id = wb.read_with(vcx, |wb, _| wb.active_tab_id().unwrap());
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            assert!(wb.tabs[&doc_id].meta.disk_metadata.read_only);
            PaneCommand::SplitDown.run(wb, window, cx);
        });
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        wb.read_with(cx, |wb, cx| {
            assert_eq!(wb.panes.model.groups.len(), 2);
            assert!(!wb.tabs[&doc_id].editor.entity().read(cx).is_editable());
        });
    });
    vcx.simulate_keystrokes("x");
    vcx.run_until_parked();
    assert_eq!(
        wb.read_with(vcx, |wb, cx| wb.tabs[&doc_id].editor.snapshot_text(cx)),
        "/* readonly 中文 */\n"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "/* readonly 中文 */\n"
    );
    std::fs::set_permissions(&path, original).unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn panes_reopen_uses_saved_encoding_and_missing_files_do_not_create_editors(
    cx: &mut TestAppContext,
) {
    let (wb, vcx, dir) = workbench(cx, "panes-reopen");
    let gbk = dir.join("legacy.c");
    let missing = dir.join("removed.c");
    std::fs::write(&gbk, [0xd6, 0xd0, b'\r', b'\n']).unwrap();
    std::fs::write(&missing, "second\n").unwrap();
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.open_or_reload_path(gbk.clone(), None, Some(TextEncoding::Gbk), window, cx)
        });
    });
    pump_until(vcx, 100, |cx| wb.read_with(cx, |wb, _| wb.tabs.len() == 1));
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.close_document(window, cx);
            wb.open_path(missing.clone(), window, cx);
        });
    });
    pump_until(vcx, 100, |cx| wb.read_with(cx, |wb, _| wb.tabs.len() == 1));
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| wb.close_document(window, cx))
    });
    std::fs::remove_file(&missing).unwrap();
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| PaneCommand::ReopenClosed.run(wb, window, cx))
    });
    pump_until(vcx, 100, |cx| {
        wb.read_with(cx, |wb, _| wb.pending_opens.is_empty())
    });
    assert!(wb.read_with(vcx, |wb, _| wb.tabs.is_empty()));
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| PaneCommand::ReopenClosed.run(wb, window, cx))
    });
    pump_until(vcx, 100, |cx| wb.read_with(cx, |wb, _| wb.tabs.len() == 1));
    wb.read_with(vcx, |wb, cx| {
        let tab = wb.active_tab().unwrap();
        assert_eq!(tab.meta.encoding, TextEncoding::Gbk);
        assert_eq!(tab.meta.line_ending, LineEnding::CrLf);
        assert_eq!(tab.editor.snapshot_text(cx), "中\n");
        assert!(!tab.meta.is_dirty());
    });
    assert_eq!(std::fs::read(&gbk).unwrap(), [0xd6, 0xd0, b'\r', b'\n']);
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn panes_do_not_move_an_editor_during_ime_composition(cx: &mut TestAppContext) {
    let (wb, vcx, dir) = workbench(cx, "panes-ime");
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let id = wb.new_untitled_tab(window, cx);
            wb.tabs[&id].editor.entity().update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "zhong", None, window, cx);
            });
            assert!(wb.tabs[&id].editor.is_composing(cx));
            PaneCommand::SplitRight.run(wb, window, cx);
            assert_eq!(wb.tabs.len(), 1);
            assert_eq!(wb.panes.model.groups.len(), 1);
            assert_eq!(wb.active_tab_id(), Some(id));
            assert!(wb.tabs[&id].editor.is_composing(cx));
            wb.tabs[&id].editor.entity().update(cx, |state, cx| {
                state.replace_text_in_range(None, "中", window, cx);
            });
            PaneCommand::SplitRight.run(wb, window, cx);
            assert_eq!(wb.panes.model.groups.len(), 2);
            assert_eq!(wb.tabs[&id].editor.snapshot_text(cx), "中");
            let owner = wb.panes.model.owner(id).unwrap();
            let other = wb
                .panes
                .model
                .groups
                .iter()
                .find(|pane| pane.id != owner)
                .unwrap()
                .id;
            wb.tabs[&id].editor.entity().update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "wen", None, window, cx);
            });
            wb.move_pane_tab(id, other, None, window, cx);
            assert_eq!(wb.panes.model.owner(id), Some(owner));
            PaneCommand::MergeAll.run(wb, window, cx);
            assert_eq!(wb.panes.model.groups.len(), 2);
            assert!(wb.tabs[&id].editor.is_composing(cx));
        });
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn panes_pointer_tab_actions_reorder_move_and_keep_dirty_close_confirmation(
    cx: &mut TestAppContext,
) {
    use gpui_kit::test::ClickOptions;
    use gpui_kit::{MouseButton, point};

    let (wb, vcx, dir) = workbench(cx, "panes-pointer");
    let opened = VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.settings_ui.config.close_tab_on_double_click = true;
            let ids: Vec<_> = (0..3).map(|_| wb.new_untitled_tab(window, cx)).collect();
            wb.tabs[&ids[0]]
                .editor
                .replace_selected_text("keep me".into(), window, cx);
            ids
        })
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        window.drag_to(("editor-tab", opened[2].0), ("editor-tab", opened[0].0), cx);
    });
    vcx.run_until_parked();
    assert_eq!(
        wb.read_with(vcx, |wb, _| wb.tab_strip.all_tab_ids()),
        vec![opened[2], opened[0], opened[1]]
    );
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        window.double_click(("editor-tab", opened[2].0), cx);
    });
    assert!(!wb.read_with(vcx, |wb, _| wb.tabs.contains_key(&opened[2])));
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        window.double_click(("editor-tab", opened[0].0), cx);
    });
    wb.read_with(vcx, |wb, _| {
        assert!(wb.has_pending_close());
        assert!(wb.tabs.contains_key(&opened[0]));
    });
    wb.update(vcx, |wb, cx| {
        wb.cancel_pending_close(cx);
        wb.settings_ui.config.close_tab_on_double_click = false;
    });
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        window.double_click(("editor-tab", opened[0].0), cx);
    });
    assert_eq!(wb.read_with(vcx, |wb, _| wb.tabs.len()), 2);
    let new_id = VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        window.click_with_options(
            "editor-tabs",
            ClickOptions::new()
                .with_count(2)
                .with_offset(point(px(1.), px(14.))),
            cx,
        );
        wb.read_with(cx, |wb, _| wb.active_tab_id().unwrap())
    });
    assert_eq!(wb.read_with(vcx, |wb, _| wb.tabs.len()), 3);
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        window.click_with_options(
            ("editor-tab", new_id.0),
            ClickOptions::new().with_button(MouseButton::Middle),
            cx,
        );
        wb.update(cx, |wb, cx| {
            wb.activate_tab(opened[0], window, cx);
            PaneCommand::SplitRight.run(wb, window, cx);
        });
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        window.click(("editor-live-context-host", opened[1].0), cx);
        assert_eq!(
            wb.read_with(cx, |wb, _| wb.active_tab_id()),
            Some(opened[1])
        );
        window.drag_to(("editor-tab", opened[0].0), ("editor-tab", opened[1].0), cx);
    });
    wb.read_with(vcx, |wb, cx| {
        assert_eq!(wb.panes.model.groups.len(), 1);
        assert_eq!(wb.tabs.len(), 2);
        assert_eq!(wb.tabs[&opened[0]].editor.snapshot_text(cx), "keep me");
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn panes_save_the_active_document_and_keep_original_bytes_after_encoding_failure(
    cx: &mut TestAppContext,
) {
    let (wb, vcx, dir) = workbench(cx, "panes-save");
    let path = dir.join("gbk.c");
    let original = [0xd6, 0xd0, b'\r', b'\n'];
    std::fs::write(&path, original).unwrap();
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.open_or_reload_path(path.clone(), None, Some(TextEncoding::Gbk), window, cx)
        });
    });
    pump_until(vcx, 100, |cx| wb.read_with(cx, |wb, _| wb.tabs.len() == 1));
    let doc_id = wb.read_with(vcx, |wb, _| wb.active_tab_id().unwrap());
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            PaneCommand::SplitRight.run(wb, window, cx);
            wb.tabs[&doc_id]
                .editor
                .apply_formatted_text("中🙂\n".into(), window, cx);
        });
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| wb.save_current(window, cx))
    });
    pump_until(vcx, 100, |cx| {
        wb.read_with(cx, |wb, _| {
            matches!(
                wb.document_banner,
                Some(DocumentBanner::LossyEncoding { .. })
            )
        })
    });
    assert_eq!(std::fs::read(&path).unwrap(), original);
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            assert!(wb.tabs[&doc_id].meta.is_dirty());
            wb.dismiss_document_banner(cx);
            wb.tabs[&doc_id]
                .editor
                .apply_formatted_text("中文\n".into(), window, cx);
        });
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| wb.save_current(window, cx))
    });
    pump_until(vcx, 100, |cx| {
        wb.read_with(cx, |wb, _| {
            !wb.tabs[&doc_id].meta.is_dirty() && !wb.tabs[&doc_id].is_saving
        })
    });
    assert_eq!(
        std::fs::read(&path).unwrap(),
        [0xd6, 0xd0, 0xce, 0xc4, b'\r', b'\n']
    );
    wb.read_with(vcx, |wb, cx| {
        assert_eq!(wb.tab_strip.find_by_path(&path), Some(doc_id));
        assert_eq!(wb.tabs.len(), 2);
        let other = wb.tabs.iter().find(|(id, _)| **id != doc_id).unwrap().1;
        assert!(other.meta.is_untitled);
        assert_eq!(other.editor.snapshot_text(cx), "");
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn panes_restore_resized_groups_after_expanding_the_active_group(cx: &mut TestAppContext) {
    let (wb, vcx, dir) = workbench(cx, "panes-resize");
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.new_untitled_tab(window, cx);
            PaneCommand::SplitRight.run(wb, window, cx);
        });
    });
    vcx.run_until_parked();
    let state = VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        let state = wb.read_with(cx, |wb, _| {
            wb.panes.resizes.values().next().unwrap().clone()
        });
        state.update(cx, |state, cx| state.resize_panel(0, px(180.), window, cx));
        window.render_frame(cx);
        state
    });
    let sizes = state.read_with(vcx, |state, _| state.sizes().clone());
    for _ in 0..2 {
        VisualTestContext::update(vcx, |window, cx| {
            wb.update(cx, |wb, cx| PaneCommand::ExpandPane.run(wb, window, cx));
            window.render_frame(cx);
        });
    }
    assert_eq!(
        state.read_with(vcx, |state, _| state.sizes().clone()),
        sizes
    );
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| PaneCommand::MergeAll.run(wb, window, cx));
        window.render_frame(cx);
        assert!(wb.read_with(cx, |wb, _| wb.panes.resizes.is_empty()));
    });
    let _ = std::fs::remove_dir_all(dir);
}
