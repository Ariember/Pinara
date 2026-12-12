use super::*;
use crate::app::tests::{pump_until, unique_test_dir};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{TestAppContext, VisualTestContext};

#[gpui_kit::test]
fn ssh_sidebar_and_failed_save_retain_the_remote_buffer(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let dir = unique_test_dir("ssh");
    let runtime = EngineRuntime::new().unwrap();
    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        PinaraWorkbench::new_with_config(
            runtime.clone(),
            None,
            None,
            WorkbenchConfig {
                config_dir: Some(dir.clone()),
                auto_probe_tools_on_startup: false,
                ..Default::default()
            },
            window,
            cx,
        )
    });
    let id = VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.show_ssh(window, cx);
            assert!(wb.ssh.dialog.is_some());
            assert!(wb.workbench_modal_open());
            wb.connect_ssh(window, cx);
            assert!(wb.ssh.error.is_some());
            assert!(wb.ssh.pending.is_none());
        });
        window.render_frame(cx);
        wb.update(cx, |wb, cx| {
            wb.ssh
                .address
                .update(cx, |i, cx| i.set_value("board", window, cx));
            wb.ssh
                .port
                .update(cx, |i, cx| i.set_value("2222", window, cx));
            wb.ssh
                .dialog
                .as_ref()
                .unwrap()
                .secret
                .update(cx, |i, cx| i.set_value("fixture password", window, cx));
            let configured = wb.ssh.host(cx).unwrap();
            assert_eq!(configured.address(), "board:2222");
            assert!(
                !configured
                    .terminal(None)
                    .command
                    .contains("fixture password")
            );
            let cancel = CancelToken::new();
            wb.ssh.pending = Some(cancel.clone());
            wb.dismiss_ssh_dialog(window, cx);
            assert!(cancel.is_cancelled());
            assert!(wb.ssh.dialog.is_none());
            wb.show_ssh(window, cx);
            assert!(
                wb.ssh
                    .dialog
                    .as_ref()
                    .unwrap()
                    .secret
                    .read(cx)
                    .value()
                    .is_empty()
            );
            wb.ssh.port.update(cx, |i, cx| i.set_value("", window, cx));
            wb.dismiss_ssh_dialog(window, cx);
            let id = DocumentId(wb.next_doc_id);
            wb.next_doc_id += 1;
            let path = "/project/main.c".to_string();
            let host = SshHost::parse("board").unwrap();
            wb.ssh
                .address
                .update(cx, |i, cx| i.set_value("board", window, cx));
            let doc = decode_document_auto(id, PathBuf::from(&path), b"one\r\ntwo\n").unwrap();
            wb.open_ssh_tab(
                RemoteFile {
                    host,
                    path: path.clone(),
                },
                doc,
                window,
                cx,
            );
            wb.browse_ssh(path, false, window, cx);
            assert!(wb.ssh.pending.is_none());
            assert_eq!(wb.tab_strip.active_id(), Some(id));
            assert!(wb.active_tab_path().is_none());
            assert!(wb.tabs[&id].meta.display_name().contains("board"));
            assert_eq!(wb.tabs[&id].meta.line_ending, LineEnding::Mixed);
            let editor = wb.tabs[&id].editor.entity().clone();
            editor.update(cx, |state, cx| state.insert("changed", window, cx));
            id
        })
    });
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        wb.update(cx, |wb, cx| {
            assert!(wb.tabs[&id].meta.is_dirty());
            wb.request_close_tab(id, window, cx);
            assert!(wb.pending_close.is_some());
            // Mixed line endings must fail before any SSH process is started.
            wb.confirm_save_and_close_pending(window, cx);
            assert!(wb.tabs[&id].is_saving);
            assert!(!wb.save_as_prompt_open);
        });
    });
    pump_until(vcx, 100, |vcx| {
        wb.read_with(vcx, |wb, _| !wb.tabs[&id].is_saving)
    });
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            assert!(wb.tabs[&id].meta.is_dirty());
            assert!(wb.tabs[&id].editor.snapshot_text(cx).contains("changed"));
            assert!(wb.ssh.error.is_some());
            wb.request_close_tab(id, window, cx);
            wb.confirm_discard_and_close_pending(window, cx);
            assert!(!wb.ssh.files.contains_key(&id));
            assert!(!wb.tabs.contains_key(&id));
        });
    });
    let _ = std::fs::remove_dir_all(dir);
}
