use super::*;
use crate::app::find::tests::{finish, mount};
use gpui_kit::component::input::{InputEvent, Redo, Undo};
use gpui_kit::{Entity, EntityInputHandler as _, TestAppContext, VisualTestContext};
use pinara_core::{
    AutoSaveMode, ExternalChangeKind, LineEnding, TextEncoding, WorkspaceEpoch, WorkspaceId,
    WorkspaceMarkers, WorkspaceTree, encode_document_bytes,
};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

#[test]
fn glob_input_preserves_brace_alternatives_and_splits_only_semicolons() {
    assert_eq!(
        split_globs(" **/*.{c,h}; ; Core/** "),
        vec!["**/*.{c,h}", "Core/**"]
    );
}

fn mount_workspace(
    cx: &mut TestAppContext,
) -> (
    Entity<PinaraWorkbench>,
    &mut VisualTestContext,
    PathBuf,
    PathBuf,
) {
    let (workbench, vcx, directory) = mount("untitled stays", cx);
    let root = directory.join("project");
    std::fs::create_dir(&root).unwrap();
    let root = pinara_core::strip_windows_verbatim_prefix(&std::fs::canonicalize(root).unwrap());
    workbench.update(vcx, |wb, _| {
        wb.workspace_epoch = WorkspaceEpoch(1);
        wb.workspace = Some(WorkspaceTree::new(
            WorkspaceId(1),
            wb.workspace_epoch,
            root.clone(),
            WorkspaceMarkers::default(),
        ));
    });
    (workbench, vcx, directory, root)
}

fn wait_until(
    workbench: &Entity<PinaraWorkbench>,
    vcx: &mut VisualTestContext,
    predicate: impl Fn(&PinaraWorkbench) -> bool,
) {
    for _ in 0..600 {
        vcx.run_until_parked();
        if workbench.read_with(vcx, |wb, _| predicate(wb)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        workbench.read_with(vcx, |wb, _| predicate(wb)),
        "workbench operation did not finish"
    );
}

fn open_document(
    workbench: &Entity<PinaraWorkbench>,
    vcx: &mut VisualTestContext,
    path: &Path,
    bytes: &[u8],
) -> DocumentId {
    std::fs::write(path, bytes).unwrap();
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| wb.open_path(path.to_path_buf(), window, cx))
    });
    wait_until(workbench, vcx, |wb| {
        wb.tab_strip.find_by_path(path).is_some()
    });
    workbench.read_with(vcx, |wb, _| wb.tab_strip.find_by_path(path).unwrap())
}

fn set_inputs(
    workbench: &Entity<PinaraWorkbench>,
    vcx: &mut VisualTestContext,
    query: &str,
    replacement: &str,
) {
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.workspace_search.input.update(cx, |input, cx| {
                input.set_value(query.to_owned(), window, cx)
            });
            wb.workspace_search
                .replacement_input
                .update(cx, |input, cx| {
                    input.set_value(replacement.to_owned(), window, cx)
                });
        })
    });
    vcx.run_until_parked();
}

fn preview_and_wait(workbench: &Entity<PinaraWorkbench>, vcx: &mut VisualTestContext) {
    workbench.update(vcx, |wb, cx| wb.preview_workspace_search_replacements(cx));
    wait_until(workbench, vcx, |wb| !wb.workspace_search.running);
}

#[gpui_kit::test]
fn preview_confirm_undo_and_manual_save_preserve_dirty_text_encoding_and_disk(
    cx: &mut TestAppContext,
) {
    let (workbench, vcx, directory, root) = mount_workspace(cx);
    let first_path = root.join("first.c");
    let bytes = encode_document_bytes(
        "灯12\n",
        TextEncoding::Utf16Le { bom: true },
        LineEnding::CrLf,
    )
    .unwrap();
    let first = open_document(&workbench, vcx, &first_path, &bytes);
    let second_path = root.join("second.c");
    let second = open_document(&workbench, vcx, &second_path, b"pin3\r\n");
    let unopened = root.join("unopened.c");
    std::fs::write(&unopened, "pin9").unwrap();
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            let tab = &wb.tabs[&first];
            let length = tab.editor.snapshot_text(cx).len();
            tab.editor
                .entity()
                .update(cx, |state, cx| state.set_selected_range(length..length, cx));
            tab.editor
                .replace_selected_text("unsaved".into(), window, cx);
            wb.workspace_search.options.regular_expression = true;
            wb.settings_ui.config.auto_save = AutoSaveMode::AfterDelay;
        })
    });
    set_inputs(&workbench, vcx, r"(灯|pin)(\d+)", "$1=$2");
    let before = workbench.read_with(vcx, |wb, cx| wb.tabs[&first].editor.snapshot_text(cx));
    preview_and_wait(&workbench, vcx);
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            assert!(
                wb.workspace_search.error.is_none(),
                "{:?}",
                wb.workspace_search.error
            );
            assert_eq!(
                wb.workspace_search
                    .preview
                    .as_ref()
                    .unwrap()
                    .documents
                    .len(),
                2
            );
            assert_eq!(wb.tabs[&first].editor.snapshot_text(cx), before);
            assert_eq!(wb.tabs[&second].editor.snapshot_text(cx), "pin3\n");
            wb.apply_workspace_search_replacements(window, cx);
            assert_eq!(wb.tabs[&first].editor.snapshot_text(cx), "灯=12\nunsaved");
            assert_eq!(wb.tabs[&second].editor.snapshot_text(cx), "pin=3\n");
            assert!(wb.workspace_replace_blocks_autosave(first));
            assert!(wb.workspace_replace_blocks_autosave(second));
            wb.autosave_document(first, window, cx);
            wb.autosave_document(second, window, cx);
            assert!(!wb.tabs[&first].is_saving);
            assert!(!wb.tabs[&second].is_saving);
            wb.activate_tab(first, window, cx);
        })
    });
    vcx.run_until_parked();
    assert_eq!(std::fs::read(&first_path).unwrap(), bytes);
    assert_eq!(std::fs::read(&second_path).unwrap(), b"pin3\r\n");
    assert_eq!(std::fs::read_to_string(&unopened).unwrap(), "pin9");
    VisualTestContext::update(vcx, |window, cx| window.dispatch_action(Box::new(Undo), cx));
    vcx.run_until_parked();
    workbench.read_with(vcx, |wb, cx| {
        assert_eq!(wb.tabs[&first].editor.snapshot_text(cx), before)
    });
    VisualTestContext::update(vcx, |window, cx| window.dispatch_action(Box::new(Redo), cx));
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| wb.save_document(first, false, window, cx))
    });
    wait_until(&workbench, vcx, |wb| {
        !wb.tabs[&first].is_saving && !wb.tabs[&first].meta.is_dirty()
    });
    workbench.read_with(vcx, |wb, _| {
        assert!(!wb.workspace_replace_blocks_autosave(first));
        assert!(!wb.workspace_search.pending_manual_save.contains_key(&first));
        assert!(wb.workspace_replace_blocks_autosave(second));
        assert_eq!(
            wb.tabs[&first].meta.encoding,
            TextEncoding::Utf16Le { bom: true }
        );
        assert_eq!(wb.tabs[&first].meta.line_ending, LineEnding::CrLf);
    });
    assert_eq!(
        std::fs::read(&first_path).unwrap(),
        encode_document_bytes(
            "灯=12\nunsaved",
            TextEncoding::Utf16Le { bom: true },
            LineEnding::CrLf
        )
        .unwrap()
    );
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn changed_closed_readonly_or_conflicted_documents_reject_the_whole_preview(
    cx: &mut TestAppContext,
) {
    let (workbench, vcx, directory, root) = mount_workspace(cx);
    let first = open_document(&workbench, vcx, &root.join("a.c"), b"pin pin");
    let second = open_document(&workbench, vcx, &root.join("b.c"), b"pin");
    set_inputs(&workbench, vcx, "pin", "new");
    preview_and_wait(&workbench, vcx);
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            let tab = &wb.tabs[&second];
            tab.editor
                .entity()
                .update(cx, |state, cx| state.set_selected_range(3..3, cx));
            tab.editor
                .replace_selected_text(" dirty".into(), window, cx);
            wb.apply_workspace_search_replacements(window, cx);
            assert!(wb.workspace_search.error.is_some());
            assert_eq!(wb.tabs[&first].editor.snapshot_text(cx), "pin pin");
            assert_eq!(wb.tabs[&second].editor.snapshot_text(cx), "pin dirty");
        })
    });
    vcx.run_until_parked();
    for condition in 0..4 {
        preview_and_wait(&workbench, vcx);
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                assert!(
                    wb.workspace_search.preview.is_some(),
                    "{:?}",
                    wb.workspace_search.error
                );
                match condition {
                    0 => wb.tabs[&second]
                        .editor
                        .entity()
                        .update(cx, |state, cx| state.set_readonly(true, cx)),
                    1 => wb
                        .tabs
                        .get_mut(&second)
                        .unwrap()
                        .meta
                        .mark_external_change(ExternalChangeKind::Modified),
                    2 => wb.workspace_epoch = WorkspaceEpoch(2),
                    _ => wb.request_close_tab(first, window, cx),
                }
                wb.apply_workspace_search_replacements(window, cx);
                assert!(wb.workspace_search.error.is_some());
                if condition != 3 {
                    assert_eq!(wb.tabs[&first].editor.snapshot_text(cx), "pin pin");
                } else {
                    assert!(!wb.tabs.contains_key(&first));
                }
                assert_eq!(wb.tabs[&second].editor.snapshot_text(cx), "pin dirty");
                wb.tabs[&second]
                    .editor
                    .entity()
                    .update(cx, |state, cx| state.set_readonly(false, cx));
                let meta = &mut wb.tabs.get_mut(&second).unwrap().meta;
                meta.external_change_kind = ExternalChangeKind::None;
                meta.external_change_detected = false;
                wb.workspace_epoch = WorkspaceEpoch(1);
            })
        });
        vcx.run_until_parked();
    }
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn invalid_patterns_limits_changed_options_and_composition_never_apply(cx: &mut TestAppContext) {
    let (workbench, vcx, directory, root) = mount_workspace(cx);
    let id = open_document(&workbench, vcx, &root.join("a.c"), b"pin pin");
    set_inputs(&workbench, vcx, "[", "new");
    workbench.update(vcx, |wb, _| {
        wb.workspace_search.options.regular_expression = true
    });
    preview_and_wait(&workbench, vcx);
    workbench.read_with(vcx, |wb, _| {
        assert!(wb.workspace_search.error.is_some());
        assert!(wb.workspace_search.preview.is_none());
    });
    set_inputs(&workbench, vcx, "pin", "new");
    workbench.update(vcx, |wb, _| wb.workspace_search.options.max_matches = 1);
    preview_and_wait(&workbench, vcx);
    workbench.update(vcx, |wb, _| {
        assert!(wb.workspace_search.error.is_some());
        assert!(wb.workspace_search.preview.is_none());
        wb.workspace_search.options.max_matches = 2_000;
    });
    preview_and_wait(&workbench, vcx);
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.workspace_search.options.whole_word = true;
            wb.apply_workspace_search_replacements(window, cx);
            assert!(wb.workspace_search.error.is_some());
            assert_eq!(wb.tabs[&id].editor.snapshot_text(cx), "pin pin");
        })
    });
    preview_and_wait(&workbench, vcx);
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.workspace_search
                .replacement_input
                .update(cx, |input, cx| {
                    input.replace_and_mark_text_in_range(None, "draft", None, window, cx);
                    cx.emit(InputEvent::PressEnter {
                        secondary: false,
                        shift: false,
                    });
                });
            wb.apply_workspace_search_replacements(window, cx);
            assert_eq!(wb.tabs[&id].editor.snapshot_text(cx), "pin pin");
            wb.workspace_search
                .replacement_input
                .update(cx, |input, cx| {
                    input.replace_text_in_range(None, "new", window, cx)
                });
        })
    });
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn search_result_keyboard_navigation_and_composition_keep_query_and_documents_intact(
    cx: &mut TestAppContext,
) {
    let (workbench, vcx, directory, root) = mount_workspace(cx);
    let id = open_document(
        &workbench,
        vcx,
        &root.join("a.c"),
        "😀 pin pin\n".as_bytes(),
    );
    set_inputs(&workbench, vcx, "pin", "new");
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.sidebar_view = crate::panels::workspace_search::SidebarView::Search;
            wb.start_workspace_search("pin".into(), window, cx);
            wb.workspace_search
                .input
                .update(cx, |input, cx| input.focus(window, cx));
        })
    });
    wait_until(&workbench, vcx, |wb| {
        !wb.workspace_search.running && wb.workspace_search.result.is_some()
    });
    workbench.update(vcx, |wb, cx| {
        wb.workspace_search
            .input
            .update(cx, |_, cx| cx.emit(InputEvent::Change));
    });
    vcx.run_until_parked();
    workbench.read_with(vcx, |wb, _| {
        assert_eq!(wb.workspace_search.selected, Some(0))
    });
    VisualTestContext::update(vcx, |window, cx| {
        window.draw(cx).clear(cx);
    });
    vcx.simulate_keystrokes("down");
    workbench.read_with(vcx, |wb, _| {
        assert_eq!(wb.workspace_search.selected, Some(1))
    });
    vcx.simulate_keystrokes("up up");
    workbench.read_with(vcx, |wb, _| {
        assert_eq!(wb.workspace_search.selected, Some(1))
    });
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    workbench.read_with(vcx, |wb, cx| {
        assert_eq!(wb.tab_strip.active_id(), Some(id));
        assert_eq!(wb.tabs[&id].editor.selected_byte_range(cx), 9..9);
        assert_eq!(wb.tabs[&id].editor.snapshot_text(cx), "😀 pin pin\n");
        assert_eq!(
            wb.workspace_search.selected,
            Some(1),
            "navigation should retain results"
        );
    });
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.tabs[&id].editor.entity().update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "draft", None, window, cx);
            });
            let composing_range = wb.tabs[&id].editor.selected_byte_range(cx);
            wb.open_selected_workspace_search_result(window, cx);
            assert!(wb.tabs[&id].editor.is_composing(cx));
            assert_eq!(wb.tabs[&id].editor.selected_byte_range(cx), composing_range);
            wb.tabs[&id].editor.entity().update(cx, |state, cx| {
                state.replace_text_in_range(None, "", window, cx);
            });
            wb.workspace_search.input.update(cx, |input, cx| {
                input.focus(window, cx);
                input.replace_and_mark_text_in_range(None, "p", None, window, cx);
                assert!(input.is_composing());
                cx.emit(InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                });
            });
            wb.move_workspace_search_result(false, cx);
            assert_eq!(wb.workspace_search.selected, Some(1));
        });
        window.draw(cx).clear(cx);
    });
    vcx.simulate_keystrokes("escape");
    workbench.read_with(vcx, |wb, cx| {
        assert!(wb.workspace_search.input.read(cx).is_composing());
        assert!(!wb.workspace_search.running);
        assert_eq!(wb.workspace_search.selected, Some(1));
    });
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.workspace_search.input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "absent", window, cx)
            });
        })
    });
    vcx.run_until_parked();
    workbench.read_with(vcx, |wb, _| assert!(wb.workspace_search.result.is_none()));
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn unopened_result_requires_normal_open_and_a_new_preview_before_replacement(
    cx: &mut TestAppContext,
) {
    let (workbench, vcx, directory, root) = mount_workspace(cx);
    let path = root.join("closed.c");
    let bytes = encode_document_bytes(
        "pin\n",
        TextEncoding::Utf16Be { bom: true },
        LineEnding::CrLf,
    )
    .unwrap();
    std::fs::write(&path, &bytes).unwrap();
    set_inputs(&workbench, vcx, "pin", "changed");
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.start_workspace_search("pin".into(), window, cx)
        })
    });
    wait_until(&workbench, vcx, |wb| {
        !wb.workspace_search.running && wb.workspace_search.result.is_some()
    });
    preview_and_wait(&workbench, vcx);
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            assert!(wb.tab_strip.find_by_path(&path).is_none());
            assert!(wb.workspace_search.preview.is_none());
            assert!(wb.workspace_search.error.is_some());
            wb.open_selected_workspace_search_result(window, cx);
        })
    });
    wait_until(&workbench, vcx, |wb| {
        wb.tab_strip.find_by_path(&path).is_some()
    });
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            let id = wb.tab_strip.find_by_path(&path).unwrap();
            wb.apply_workspace_search_replacements(window, cx);
            assert_eq!(wb.tabs[&id].editor.snapshot_text(cx), "pin\n");
        })
    });
    preview_and_wait(&workbench, vcx);
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            let id = wb.tab_strip.find_by_path(&path).unwrap();
            assert_eq!(
                wb.workspace_search
                    .preview
                    .as_ref()
                    .unwrap()
                    .documents
                    .len(),
                1
            );
            wb.apply_workspace_search_replacements(window, cx);
            assert_eq!(wb.tabs[&id].editor.snapshot_text(cx), "changed\n");
            assert_eq!(
                wb.tabs[&id].meta.encoding,
                TextEncoding::Utf16Be { bom: true }
            );
            assert_eq!(wb.tabs[&id].meta.line_ending, LineEnding::CrLf);
        })
    });
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn aggregate_expansion_overflow_leaves_all_buffers_versions_and_disk_unchanged(
    cx: &mut TestAppContext,
) {
    let (workbench, vcx, directory, root) = mount_workspace(cx);
    let source = "a".repeat(16 * 1024);
    let first_path = root.join("first.c");
    let second_path = root.join("second.c");
    let first = open_document(&workbench, vcx, &first_path, source.as_bytes());
    let second = open_document(&workbench, vcx, &second_path, source.as_bytes());
    set_inputs(&workbench, vcx, "(a+)", &"${1}".repeat(600));
    let versions = workbench.update(vcx, |wb, _| {
        wb.workspace_search.options.regular_expression = true;
        [wb.tabs[&first].meta.version, wb.tabs[&second].meta.version]
    });
    preview_and_wait(&workbench, vcx);
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            assert!(wb.workspace_search.preview.is_none());
            let expected = tr!(
                "workbench.search_options.replacement_too_large",
                limit =
                    pinara_engine::workspace::search::MAX_REPLACEMENT_BYTES - 600 * source.len()
            );
            assert!(
                wb.workspace_search
                    .error
                    .as_ref()
                    .unwrap()
                    .contains(&expected)
            );
            wb.apply_workspace_search_replacements(window, cx);
            for (id, version) in [first, second].into_iter().zip(versions) {
                assert_eq!(wb.tabs[&id].editor.snapshot_text(cx), source);
                assert_eq!(wb.tabs[&id].meta.version, version);
                assert!(!wb.tabs[&id].meta.is_dirty());
                assert!(!wb.tabs[&id].is_saving);
                assert!(!wb.workspace_search.pending_manual_save.contains_key(&id));
            }
        })
    });
    assert_eq!(std::fs::read(&first_path).unwrap(), source.as_bytes());
    assert_eq!(std::fs::read(&second_path).unwrap(), source.as_bytes());
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn pending_previews_reject_changed_unmatched_documents_and_obey_cancel_and_restart(
    cx: &mut TestAppContext,
) {
    let (workbench, vcx, directory, root) = mount_workspace(cx);
    let first = open_document(&workbench, vcx, &root.join("a.c"), b"pin");
    let second = open_document(&workbench, vcx, &root.join("b.c"), b"none");
    set_inputs(&workbench, vcx, "pin", "new");
    VisualTestContext::update(vcx, |window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.preview_workspace_search_replacements(cx);
            assert!(wb.workspace_search.running);
            assert!(wb.workspace_search.preview.is_none());
            wb.tabs[&second].editor.entity().update(cx, |editor, cx| {
                editor.set_value("pin", window, cx);
            });
        })
    });
    wait_until(&workbench, vcx, |wb| !wb.workspace_search.running);
    workbench.update(vcx, |wb, cx| {
        assert!(wb.workspace_search.preview.is_none());
        assert!(
            wb.workspace_search
                .error
                .as_ref()
                .unwrap()
                .contains(tr!("workbench.search_options.stale_preview"))
        );
        wb.preview_workspace_search_replacements(cx);
        let cancel = wb.workspace_search.cancel.clone().unwrap();
        wb.cancel_workspace_search(cx);
        assert!(cancel.is_cancelled());
        assert!(wb.workspace_search.preview.is_none());
        wb.preview_workspace_search_replacements(cx);
        let superseded = wb.workspace_search.cancel.clone().unwrap();
        wb.preview_workspace_search_replacements(cx);
        assert!(superseded.is_cancelled());
    });
    wait_until(&workbench, vcx, |wb| !wb.workspace_search.running);
    workbench.read_with(vcx, |wb, cx| {
        let preview = wb.workspace_search.preview.as_ref().unwrap();
        assert_eq!(preview.epoch, wb.workspace_search.epoch);
        assert_eq!(preview.documents.len(), 2);
        assert_eq!(wb.tabs[&first].editor.snapshot_text(cx), "pin");
    });
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn pending_previews_reject_input_workspace_and_permission_changes(cx: &mut TestAppContext) {
    let (workbench, vcx, directory, root) = mount_workspace(cx);
    let id = open_document(&workbench, vcx, &root.join("a.c"), b"pin");
    for condition in 0..5 {
        set_inputs(&workbench, vcx, "pin", "new");
        VisualTestContext::update(vcx, |window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.preview_workspace_search_replacements(cx);
                match condition {
                    0 => wb
                        .workspace_search
                        .input
                        .update(cx, |input, cx| input.set_value("none", window, cx)),
                    1 => wb
                        .workspace_search
                        .replacement_input
                        .update(cx, |input, cx| input.set_value("other", window, cx)),
                    2 => wb.workspace_search.options.whole_word = true,
                    3 => wb.workspace_epoch = WorkspaceEpoch(2),
                    _ => wb.toggle_active_tab_readonly(cx),
                }
            })
        });
        wait_until(&workbench, vcx, |wb| !wb.workspace_search.running);
        workbench.update(vcx, |wb, cx| {
            assert!(
                wb.workspace_search.preview.is_none(),
                "condition {condition}"
            );
            if condition >= 2 {
                assert!(wb.workspace_search.error.is_some());
            }
            assert_eq!(wb.tabs[&id].editor.snapshot_text(cx), "pin");
            wb.workspace_search.options.whole_word = false;
            wb.workspace_epoch = WorkspaceEpoch(1);
            if condition == 4 {
                wb.toggle_active_tab_readonly(cx);
            }
        });
    }
    assert_eq!(std::fs::read(root.join("a.c")).unwrap(), b"pin");
    finish(workbench, vcx, directory);
}

#[gpui_kit::test]
fn snapshot_rejects_newly_opened_documents_and_limits_inputs_before_starting_work(
    cx: &mut TestAppContext,
) {
    let (workbench, vcx, directory, root) = mount_workspace(cx);
    open_document(&workbench, vcx, &root.join("a.c"), b"pin");
    set_inputs(&workbench, vcx, "pin", "new");
    let snapshot = workbench.read_with(vcx, |wb, cx| PreviewSnapshot::capture(wb, cx).unwrap());
    open_document(&workbench, vcx, &root.join("b.c"), b"pin");
    workbench.read_with(vcx, |wb, cx| assert!(!snapshot.matches(wb, cx)));
    set_inputs(&workbench, vcx, "pin", &"x".repeat(64 * 1024));
    workbench.update(vcx, |wb, cx| {
        wb.preview_workspace_search_replacements(cx);
        assert!(!wb.workspace_search.running);
        assert!(wb.workspace_search.preview.is_none());
        let expected = tr!(
            "workbench.search_options.snapshot_too_large",
            limit = 64 * 1024
        );
        assert!(
            wb.workspace_search
                .error
                .as_ref()
                .unwrap()
                .contains(&expected)
        );
    });
    assert_eq!(std::fs::read(root.join("a.c")).unwrap(), b"pin");
    assert_eq!(std::fs::read(root.join("b.c")).unwrap(), b"pin");
    finish(workbench, vcx, directory);
}
