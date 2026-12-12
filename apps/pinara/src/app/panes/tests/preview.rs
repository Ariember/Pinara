use super::*;

fn open_preview(
    wb: &Entity<PinaraWorkbench>,
    vcx: &mut VisualTestContext,
    path: &Path,
) -> DocumentId {
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.open_pane_preview(path.to_path_buf(), window, cx)
        });
    });
    pump_until(vcx, 100, |cx| {
        wb.read_with(cx, |wb, _| wb.pending_opens.is_empty())
    });
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let id = wb.tab_strip.find_by_path(path).unwrap();
            wb.complete_pane_preview(path, Some(id), window, cx);
            id
        })
    })
}

#[gpui_kit::test]
fn panes_preview_replaces_only_after_success_and_preserves_pinned_and_edited_tabs(
    cx: &mut TestAppContext,
) {
    let (wb, vcx, dir) = workbench(cx, "panes-preview");
    wb.update(vcx, |wb, _| wb.settings_ui.config.preview_tabs = true);
    let paths: Vec<_> = (0..4)
        .map(|index| dir.join(format!("预览{index}.c")))
        .collect();
    for path in &paths {
        std::fs::write(path, "/* 中文🙂 */\r\n").unwrap();
    }
    let first = open_preview(&wb, vcx, &paths[0]);
    let missing = dir.join("missing.c");
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.open_pane_preview(missing.clone(), window, cx)
        })
    });
    pump_until(vcx, 100, |cx| {
        wb.read_with(cx, |wb, _| wb.pending_opens.is_empty())
    });
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.complete_pane_preview(&missing, None, window, cx);
            assert!(wb.tabs.contains_key(&first));
            assert!(wb.panes.previews.contains(&first));
        })
    });
    let second = open_preview(&wb, vcx, &paths[1]);
    wb.update(vcx, |wb, cx| {
        assert!(!wb.tabs.contains_key(&first));
        assert!(wb.panes.closed.is_empty());
        wb.toggle_pane_tab_pin(second, cx);
    });
    let third = open_preview(&wb, vcx, &paths[2]);
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.tabs[&third]
                .editor
                .replace_selected_text("edit🙂".into(), window, cx);
        })
    });
    vcx.run_until_parked();
    let fourth = open_preview(&wb, vcx, &paths[3]);
    wb.read_with(vcx, |wb, cx| {
        assert!(wb.tabs.contains_key(&second));
        assert!(wb.tabs[&third].meta.is_dirty());
        assert!(wb.tabs[&third].editor.snapshot_text(cx).contains("edit🙂"));
        assert!(!wb.panes.previews.contains(&third));
        assert!(wb.panes.previews.contains(&fourth));
        assert_eq!(wb.tabs.len(), 3);
    });
    for path in paths {
        assert_eq!(std::fs::read_to_string(path).unwrap(), "/* 中文🙂 */\r\n");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn panes_preview_disabled_and_pending_double_click_keep_regular_tabs(cx: &mut TestAppContext) {
    let (wb, vcx, dir) = workbench(cx, "panes-preview-double");
    let first = dir.join("one.c");
    let second = dir.join("two.c");
    std::fs::write(&first, "one\n").unwrap();
    std::fs::write(&second, "two\n").unwrap();
    let id = open_preview(&wb, vcx, &first);
    wb.update(vcx, |wb, _| {
        assert!(!wb.panes.previews.contains(&id));
        wb.settings_ui.config.preview_tabs = true;
    });
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.open_pane_preview(second.clone(), window, cx);
            wb.open_permanent_pane_path(second.clone(), window, cx);
        })
    });
    pump_until(vcx, 100, |cx| {
        wb.read_with(cx, |wb, _| wb.pending_opens.is_empty())
    });
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let second_id = wb.tab_strip.find_by_path(&second).unwrap();
            wb.complete_pane_preview(&second, Some(second_id), window, cx);
            assert!(wb.panes.previews.is_empty());
            assert_eq!(wb.tabs.len(), 2);
        })
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn panes_preview_double_click_promotes_before_double_close_setting(cx: &mut TestAppContext) {
    let (wb, vcx, dir) = workbench(cx, "panes-preview-tab-double");
    wb.update(vcx, |wb, _| {
        wb.settings_ui.config.preview_tabs = true;
        wb.settings_ui.config.close_tab_on_double_click = true;
    });
    let path = dir.join("one.c");
    std::fs::write(&path, "one\n").unwrap();
    let id = open_preview(&wb, vcx, &path);
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        window.double_click(("editor-tab", id.0), cx);
    });
    wb.read_with(vcx, |wb, _| {
        assert!(wb.tabs.contains_key(&id));
        assert!(!wb.panes.previews.contains(&id));
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn panes_preview_keeps_a_saving_tab_and_stale_completion_cannot_replace_it(
    cx: &mut TestAppContext,
) {
    let (wb, vcx, dir) = workbench(cx, "panes-preview-saving");
    wb.update(vcx, |wb, _| wb.settings_ui.config.preview_tabs = true);
    let first = dir.join("saving.c");
    let second = dir.join("later.c");
    std::fs::write(&first, "saved\n").unwrap();
    std::fs::write(&second, "later\n").unwrap();
    let first_id = open_preview(&wb, vcx, &first);
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.tabs.get_mut(&first_id).unwrap().is_saving = true;
            wb.request_close_tab(first_id, window, cx);
            assert!(wb.tabs.contains_key(&first_id));
        })
    });
    let second_id = open_preview(&wb, vcx, &second);
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            assert!(wb.tabs.contains_key(&first_id));
            assert!(!wb.panes.previews.contains(&first_id));
            wb.tabs.get_mut(&first_id).unwrap().is_saving = false;
            wb.complete_pane_preview(&first, Some(first_id), window, cx);
            assert!(wb.panes.previews.contains(&second_id));
            assert!(!wb.panes.previews.contains(&first_id));
            wb.request_close_tab(first_id, window, cx);
            assert!(!wb.tabs.contains_key(&first_id));
        })
    });
    assert_eq!(std::fs::read_to_string(first).unwrap(), "saved\n");
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn panes_clipboard_commands_use_the_requested_tab_and_leave_clipboard_on_failure(
    cx: &mut TestAppContext,
) {
    let (wb, vcx, dir) = workbench(cx, "panes-clipboard");
    let path = dir.join("源🙂.c");
    std::fs::write(&path, "text\n").unwrap();
    let id = open_preview(&wb, vcx, &path);
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let other = wb.new_untitled_tab(window, cx);
            wb.copy_pane_tab_path(id, PaneCommand::CopyFileName, cx);
            assert_eq!(
                cx.read_from_clipboard().unwrap().text(),
                Some("源🙂.c".into())
            );
            assert_eq!(wb.active_tab_id(), Some(other));
            wb.copy_pane_tab_path(other, PaneCommand::CopyAbsolutePath, cx);
            assert_eq!(
                cx.read_from_clipboard().unwrap().text(),
                Some("源🙂.c".into())
            );
            wb.copy_pane_tab_path(id, PaneCommand::CopyRelativePath, cx);
            assert_eq!(
                cx.read_from_clipboard().unwrap().text(),
                Some("源🙂.c".into())
            );
        })
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn panes_preview_rapid_requests_keep_only_the_latest_result(cx: &mut TestAppContext) {
    let (wb, vcx, dir) = workbench(cx, "panes-preview-race");
    wb.update(vcx, |wb, _| wb.settings_ui.config.preview_tabs = true);
    let first = dir.join("first.c");
    let second = dir.join("second.c");
    std::fs::write(&first, "first\n").unwrap();
    std::fs::write(&second, "second\n").unwrap();
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.open_pane_preview(first.clone(), window, cx);
            wb.open_pane_preview(second.clone(), window, cx);
            assert!(
                wb.panes
                    .stale_previews
                    .contains_key(&FilePathKey::from_path(&first))
            );
        })
    });
    pump_until(vcx, 100, |cx| {
        wb.read_with(cx, |wb, _| wb.pending_opens.is_empty())
    });
    wb.read_with(vcx, |wb, _| {
        assert_eq!(wb.tabs.len(), 1);
        let id = wb.tab_strip.find_by_path(&second).unwrap();
        assert_eq!(wb.active_tab_id(), Some(id));
        assert!(wb.panes.previews.contains(&id));
        assert!(wb.panes.stale_previews.is_empty());
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn panes_preview_reselecting_a_pending_file_reuses_the_latest_request(cx: &mut TestAppContext) {
    let (wb, vcx, dir) = workbench(cx, "panes-preview-reselect");
    wb.update(vcx, |wb, _| wb.settings_ui.config.preview_tabs = true);
    let first = dir.join("first.c");
    let second = dir.join("second.c");
    std::fs::write(&first, "first\n").unwrap();
    std::fs::write(&second, "second\n").unwrap();
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.open_pane_preview(first.clone(), window, cx);
            wb.open_pane_preview(second.clone(), window, cx);
            wb.open_pane_preview(first.clone(), window, cx);
        })
    });
    pump_until(vcx, 100, |cx| {
        wb.read_with(cx, |wb, _| wb.pending_opens.is_empty())
    });
    wb.read_with(vcx, |wb, _| {
        assert_eq!(wb.tabs.len(), 1);
        let id = wb.tab_strip.find_by_path(&first).unwrap();
        assert_eq!(wb.active_tab_id(), Some(id));
        assert!(wb.panes.previews.contains(&id));
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn panes_preview_stale_load_error_does_not_cover_the_latest_document(cx: &mut TestAppContext) {
    let (wb, vcx, dir) = workbench(cx, "panes-preview-stale-error");
    wb.update(vcx, |wb, _| wb.settings_ui.config.preview_tabs = true);
    let missing = dir.join("missing.c");
    let path = dir.join("current.c");
    std::fs::write(&path, "current\n").unwrap();
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.open_pane_preview(missing.clone(), window, cx);
            wb.open_pane_preview(path.clone(), window, cx);
        });
    });
    pump_until(vcx, 100, |cx| {
        wb.read_with(cx, |wb, _| wb.pending_opens.is_empty())
    });
    wb.read_with(vcx, |wb, _| {
        assert_eq!(wb.tabs.len(), 1);
        assert_eq!(wb.active_tab_id(), wb.tab_strip.find_by_path(&path));
        assert!(wb.document_banner.is_none());
        assert!(wb.status_notice.is_empty());
    });
    let _ = std::fs::remove_dir_all(dir);
}
