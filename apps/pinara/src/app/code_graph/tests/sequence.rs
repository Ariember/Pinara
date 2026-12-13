use super::*;
use pinara_core::code_graph::SequenceKind;

pub(super) const QUEUE_EXAMPLE: &str = r#"typedef void (*Entry)(void *);
void xTaskCreate(Entry, const char*, int, void*, int, void*);
void HAL_UART_RegisterCallback(void*, int, Entry);
int xQueueSend(void*, void*, int);
int xQueueReceive(void*, void*, int);
int xQueueSendFromISR(void*, void*, void*);
static void *displayQueue;

static void ParseFrame(void *p) {
    xQueueSend(displayQueue, p, 0);
}
void RxTask(void *p) {
    ParseFrame(p);
}
void OnRx(void *p) {
    xQueueSendFromISR(displayQueue, p, 0);
}
void DisplayTask(void *p) {
    xQueueReceive(displayQueue, p, 10);
}
int main(void) {
    xTaskCreate(RxTask, "rx", 128, 0, 1, 0);
    xTaskCreate(DisplayTask, "display", 128, 0, 1, 0);
    HAL_UART_RegisterCallback(0, 1, &OnRx);
    return 0;
}
"#;

#[gpui_kit::test]
#[ignore = "requires PINARA_CLANGD with textDocument/ast and symbolInfo"]
fn code_graph_sequence_navigates_senders_registration_and_restores_view(cx: &mut TestAppContext) {
    let root = unique_test_dir("graph-sequence");
    let file = root.join("main.c");
    std::fs::write(&file, QUEUE_EXAMPLE).unwrap();
    write_database(&root, &[&file]);
    let (wb, vcx) = setup(cx, &root);
    start_real(&wb, vcx, &root);
    click(vcx, "btn-sidebar-code-graph");
    let panel = graph(&wb, vcx);
    ready(&panel, vcx);
    vcx.simulate_keystrokes("ctrl-f d i s p l a y tab p");
    ready(&panel, vcx);
    let original = panel.read_with(vcx, |p, _| p.frame.selected.unwrap());
    VisualTestContext::update(vcx, |window, cx| {
        panel.update(cx, |p, cx| {
            p.toggle_sequence(window, cx);
            let cancel = p.sequence_cancel.clone().unwrap();
            p.toggle_sequence(window, cx);
            assert!(cancel.is_cancelled());
            assert!(!p.showing_sequence());
        });
    });
    click(vcx, "code-graph-sequence");
    ready(&panel, vcx);
    wb.read_with(vcx, |wb, _| assert!(wb.tabs.is_empty()));
    let (rx, tx, cb, register) = panel.read_with(vcx, |p, _| {
        let mode = p.sequence.as_ref().unwrap();
        assert_eq!(mode.skipped, 0);
        let events = &mode.graph.events;
        let find = |kind| events.iter().position(|e| e.kind == kind).unwrap();
        let rx = find(SequenceKind::Receive);
        assert_eq!(mode.selected, Some(rx));
        assert_eq!(mode.graph.links.iter().filter(|l| l.to == rx).count(), 2);
        (
            rx,
            find(SequenceKind::Send),
            find(SequenceKind::Callback),
            find(SequenceKind::Register),
        )
    });
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        window.click(("code-sequence-peer", tx), cx);
        assert_eq!(panel.read(cx).active_selection(), Some(tx));
        window.render_frame(cx);
        window.click("code-graph-source", cx);
    });
    pump_until(vcx, 500, |cx| {
        wb.read_with(cx, |wb, _| {
            wb.active_tab_path() == Some(&file) && !wb.has_pending_diagnostic_navigation()
        })
    });
    wb.read_with(vcx, |wb, cx| {
        assert!(wb.has_suspended_graph());
        assert_eq!(
            wb.editor_adapter()
                .cursor_lsp_position(panel.read(cx).context.encoding, cx),
            LspPosition::new(9, 4)
        );
    });
    click(vcx, "btn-return-code-graph");
    panel.read_with(vcx, |p, _| assert_eq!(p.active_selection(), Some(tx)));
    vcx.simulate_keystrokes("ctrl-f o n r x tab");
    panel.read_with(vcx, |p, _| assert_eq!(p.active_selection(), Some(cb)));
    vcx.simulate_resize(size(px(720.), px(620.)));
    VisualTestContext::update(vcx, |window, cx| {
        crate::language::apply(pinara_core::LanguagePreference::English, cx);
        window.render_frame(cx);
        window.render_frame(cx);
        let modal = window.find("code-graph-modal").bounds();
        for control in [
            "code-graph-sequence-back",
            "code-graph-source",
            "code-graph-close",
        ] {
            assert!(modal.contains(&window.find(control).bounds().center()));
        }
        window.click(("code-sequence-peer", register), cx);
        assert_eq!(panel.read(cx).active_selection(), Some(register));
        crate::language::apply(pinara_core::LanguagePreference::Chinese, cx);
        window.render_frame(cx);
        window.press("enter", cx);
    });
    pump_until(vcx, 500, |cx| {
        wb.read_with(cx, |wb, _| {
            wb.has_suspended_graph() && !wb.has_pending_diagnostic_navigation()
        })
    });
    wb.read_with(vcx, |wb, cx| {
        assert_eq!(
            wb.editor_adapter()
                .cursor_lsp_position(panel.read(cx).context.encoding, cx),
            LspPosition::new(23, 4)
        );
    });
    click(vcx, "btn-return-code-graph");
    vcx.simulate_keystrokes("escape");
    panel.read_with(vcx, |p, cx| {
        assert!(!p.showing_sequence());
        assert_eq!(p.active_selection(), Some(original));
        assert!(p.paths.is_some());
        assert_eq!(p.search.read(cx).value().as_ref(), "display");
    });
    vcx.simulate_keystrokes("q");
    ready(&panel, vcx);
    VisualTestContext::update(vcx, |window, cx| {
        assert!(panel.read(cx).showing_sequence());
        wb.update(cx, |wb, cx| {
            wb.editor_adapter().apply_formatted_text(
                "int main(void) {return 0;}".into(),
                window,
                cx,
            )
        });
    });
    pump_until(vcx, 400, |cx| panel.read_with(cx, |p, _| p.stale));
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("code-graph-canvas").is_none());
        panel.update(cx, |p, cx| p.jump(rx, window, cx));
        assert!(wb.read(cx).is_code_graph_open());
        window.click("code-graph-refresh", cx);
    });
    let panel = graph(&wb, vcx);
    ready(&panel, vcx);
    click(vcx, "code-graph-sequence");
    ready(&panel, vcx);
    panel.read_with(vcx, |p, _| {
        assert!(p.sequence.as_ref().unwrap().graph.events.is_empty())
    });
    click(vcx, "code-graph-sequence-back");
    click(vcx, "code-graph-close");
    wb.update(vcx, |wb, cx| wb.stop_lsp_server(cx));
    let _ = std::fs::remove_dir_all(root);
}
