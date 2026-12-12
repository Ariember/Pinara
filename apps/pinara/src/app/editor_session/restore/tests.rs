use gpui_kit::{EntityInputHandler as _, TestAppContext, VisualTestContext};
use pinara_core::TextEncoding;

use crate::app::editor_session::tests::{Directory, ready, setup};
use crate::app::tests::pump_until;

use super::*;

fn stage(wb: &mut PinaraWorkbench, path: &Path, cx: &App) {
    wb.editor_session.restore = Some(Restore {
        epoch: wb.workspace_epoch,
        remaining: VecDeque::new(),
        active_path: None,
        guard: wb.editor_session_guard(cx),
    });
    wb.editor_session.in_flight = Some(PendingOpen {
        tab: EditorTab {
            path: path.to_path_buf(),
            encoding: Some(TextEncoding::Utf8 { bom: false }),
            readonly: false,
            line: 0,
            column: 0,
        },
        epoch: wb.workspace_epoch,
        guard: wb.editor_session_guard(cx),
        started: Instant::now(),
        accepted: false,
    });
}

#[gpui_kit::test]
fn late_restore_rejects_user_input_selection_other_open_and_workspace_switch(
    cx: &mut TestAppContext,
) {
    let directory = Directory::new();
    let live = directory.file("live.c");
    let pending = directory.file("restore.c");
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| wb.open_path(live.clone(), window, cx))
    });
    pump_until(cx, 600, |cx| wb.read_with(cx, |wb, _| !wb.tabs.is_empty()));
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            stage(wb, &pending, cx);
            assert!(wb.accept_editor_session_open(&pending, cx));
            stage(wb, &pending, cx);
            wb.active_tab()
                .unwrap()
                .editor
                .entity()
                .update(cx, |state, cx| {
                    state.replace_text_in_range(None, "user input", window, cx)
                });
            assert!(!wb.accept_editor_session_open(&pending, cx));

            stage(wb, &pending, cx);
            wb.active_tab().unwrap().editor.jump_to_line_column(
                2,
                Some(2),
                ColumnUnit::Char,
                window,
                cx,
            );
            assert!(!wb.accept_editor_session_open(&pending, cx));

            stage(wb, &pending, cx);
            let requested = directory.0.join("user-request.c");
            wb.pending_opens
                .insert(FilePathKey::from_path(&requested), requested);
            assert!(!wb.accept_editor_session_open(&pending, cx));
            wb.pending_opens.clear();

            stage(wb, &pending, cx);
            wb.workspace_epoch.0 += 1;
            assert!(!wb.accept_editor_session_open(&pending, cx));
            assert!(
                wb.active_tab()
                    .unwrap()
                    .editor
                    .snapshot_text(cx)
                    .contains("user input")
            );
        })
    });
}

#[gpui_kit::test]
fn deadline_and_disabled_restore_reject_late_loads(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let path = directory.file("restore.c");
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    wb.update(cx, |wb, cx| {
        stage(wb, &path, cx);
        wb.editor_session.in_flight.as_mut().unwrap().started =
            Instant::now() - IO_TIMEOUT - Duration::from_secs(1);
        assert!(!wb.accept_editor_session_open(&path, cx));
        stage(wb, &path, cx);
        wb.settings_ui.config.restore_editor_tabs = false;
        assert!(!wb.accept_editor_session_open(&path, cx));
    });
}

#[gpui_kit::test]
fn expired_load_releases_snapshotting_and_its_late_result_is_rejected(cx: &mut TestAppContext) {
    let directory = Directory::new();
    let path = directory.file("restore.c");
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            stage(wb, &path, cx);
            wb.editor_session.in_flight.as_mut().unwrap().started =
                Instant::now() - IO_TIMEOUT - Duration::from_secs(1);
            wb.advance_editor_session(window, cx);
            assert!(wb.editor_session.in_flight.is_none());
            assert!(wb.editor_session.restore.is_none());
            assert!(!wb.accept_editor_session_open(&path, cx));
            assert!(
                wb.accept_editor_session_open(&path, cx),
                "a subsequent user open is independent"
            );
        })
    });
}

#[gpui_kit::test]
fn explicit_navigation_to_the_loading_file_keeps_its_requested_cursor(cx: &mut TestAppContext) {
    use crate::panels::diagnostics::{JumpTarget, PendingDiagnosticNavigation};
    let directory = Directory::new();
    let path = directory.file("restore.c");
    let (wb, cx) = setup(cx, &directory, false);
    ready(&wb, cx);
    wb.update(cx, |wb, cx| {
        stage(wb, &path, cx);
        wb.build_panel.diagnostics.pending_navigation = Some(PendingDiagnosticNavigation {
            target_key: FilePathKey::from_path(&path),
            target: JumpTarget::Location(2, Some(4), ColumnUnit::Char),
            workspace_epoch: wb.workspace_epoch,
        });
        assert!(wb.accept_editor_session_open(&path, cx));
        assert!(wb.editor_session.in_flight.is_none());
        assert!(wb.editor_session.restore.is_none());
        assert!(wb.build_panel.diagnostics.pending_navigation.is_some());
    });
}
