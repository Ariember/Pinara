#[cfg(target_os = "windows")]
mod native;
mod paused;
mod sequence;

use super::*;
use crate::app::tests::{pump_until, unique_test_dir};
use crate::workbench::WorkbenchConfig;
use gpui_kit::base::{ReduceMotionPreference, set_reduce_motion_preference};
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{ScrollDelta, SharedString, TestAppContext, VisualTestContext, point, px, size};
use pinara_core::{LspProcessConfig, WorkspaceTrustState};
use pinara_engine::EngineRuntime;

fn setup<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
) -> (Entity<PinaraWorkbench>, &'a mut VisualTestContext) {
    cx.background_executor.allow_parking();
    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        crate::app::bind_shortcuts(cx);
        set_reduce_motion_preference(ReduceMotionPreference::Reduce, cx);
        PinaraWorkbench::new_with_config(
            EngineRuntime::new().unwrap(),
            Some(root.to_owned()),
            None,
            WorkbenchConfig {
                config_dir: Some(root.join(".test-config")),
                artifact_cache_dir: Some(root.join(".test-artifacts")),
                auto_probe_tools_on_startup: false,
                ..WorkbenchConfig::default()
            },
            window,
            cx,
        )
    });
    vcx.simulate_resize(size(px(1280.), px(800.)));
    pump_until(vcx, 900, |cx| {
        wb.read_with(cx, |wb, _| {
            wb.is_workspace_trust_modal_open()
                && wb.settings_ui.config_loaded
                && !wb.is_cmake_inspecting()
        })
    });
    (wb, vcx)
}

fn click(vcx: &mut VisualTestContext, id: &str) {
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        window.click(SharedString::from(id.to_owned()), cx);
    });
    vcx.run_until_parked();
}

fn graph(wb: &Entity<PinaraWorkbench>, vcx: &mut VisualTestContext) -> Entity<GraphPanel> {
    wb.read_with(vcx, |wb, _| {
        wb.code_graph.as_ref().expect("graph modal").panel.clone()
    })
}

fn ready(panel: &Entity<GraphPanel>, vcx: &mut VisualTestContext) {
    pump_until(vcx, 1000, |cx| {
        panel.read_with(cx, |graph, _| {
            assert!(graph.blocked.is_none(), "{:?}", graph.blocked);
            assert!(!graph.stale);
            !graph.any_busy()
        })
    });
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
    });
}

#[gpui_kit::test]
fn code_graph_sidebar_restricted_workspace_and_modal_focus(cx: &mut TestAppContext) {
    let root = unique_test_dir("graph-restricted");
    std::fs::write(root.join("main.c"), "int main(void){return 0;}").unwrap();
    let (wb, vcx) = setup(cx, &root);
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.apply_workspace_trust_choice(WorkspaceTrustState::Untrusted, false, window, cx)
        });
    });
    click(vcx, "btn-toggle-sidebar");
    click(vcx, "btn-sidebar-code-graph");
    let panel = graph(&wb, vcx);
    panel.read_with(vcx, |panel, _| {
        assert!(matches!(panel.blocked, Some((_, Recovery::Trust))));
        assert!(panel.frame.graph.nodes().is_empty());
    });
    wb.read_with(vcx, |wb, _| {
        assert!(wb.is_code_graph_open() && wb.workbench_modal_open());
        assert!(wb.lsp_state.active_session_id.is_none());
        assert!(wb.lsp_state.service.snapshot().session_id.is_none());
    });
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        let rect = window.find("code-graph-modal").bounds();
        assert!(rect.size.width > window.viewport_size().width * 0.9);
        assert!(rect.size.height > window.viewport_size().height * 0.85);
        assert!(window.try_find("code-graph-canvas").is_none());
        window.press("escape", cx);
    });
    vcx.run_until_parked();
    wb.read_with(vcx, |wb, _| assert!(wb.code_graph.is_none()));
    panel.read_with(vcx, |p, _| assert!(p.context.cancel.is_cancelled()));
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui_kit::test]
fn code_graph_loading_progress_stages_cancel_and_reduced_motion(cx: &mut TestAppContext) {
    let root = unique_test_dir("graph-progress");
    std::fs::write(root.join("main.c"), "int main(void){return 0;}").unwrap();
    let (wb, vcx) = setup(cx, &root);
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.settings_ui.config.lsp_auto_start = false;
            wb.apply_workspace_trust_choice(WorkspaceTrustState::Trusted, false, window, cx);
            wb.lsp_state.status = LspLifecycleStatus::Starting;
            wb.on_open_code_graph(&OpenCodeGraph, window, cx);
        });
    });
    let panel = graph(&wb, vcx);

    // Reduced-motion mode renders loading emblem & indeterminate/determinate bars
    // without scheduling continuous animation frames.
    VisualTestContext::update(vcx, |window, cx| {
        set_reduce_motion_preference(ReduceMotionPreference::Reduce, cx);
        window.render_frame(cx);
        // Drain any one-shot workbench layout callback from closing the trust modal.
        let _ = window.simulate_next_frame(cx);
        window.render_frame(cx);
        assert!(window.try_find("code-graph-loading").is_some());
        assert!(window.try_find("code-graph-loading-emblem").is_some());
        assert!(window.try_find("code-graph-progress").is_some());
        assert!(window.try_find("code-graph-cancel").is_some());
        assert!(window.try_find("code-graph-busy-bar").is_none());
        assert_eq!(window.simulate_next_frame(cx), 0);

        panel.update(cx, |p, cx| {
            p.progress = Some(GraphProgress::Sources(1, 43));
            cx.notify();
        });
        window.render_frame(cx);
        assert_eq!(window.simulate_next_frame(cx), 0);

        panel.update(cx, |p, cx| {
            p.progress = Some(GraphProgress::Relations(18, 43));
            cx.notify();
        });
        window.render_frame(cx);
        assert_eq!(window.simulate_next_frame(cx), 0);
    });

    // Animated mode drives emblem wave & two-stage spring progress across Sources -> Relations.
    VisualTestContext::update(vcx, |window, cx| {
        set_reduce_motion_preference(ReduceMotionPreference::Allow, cx);
        panel.update(cx, |p, cx| {
            p.progress = Some(GraphProgress::Sources(12, 43));
            cx.notify();
        });
        window.render_frame(cx);
    });
    vcx.executor().advance_clock(Duration::from_millis(64));
    VisualTestContext::update(vcx, |window, cx| {
        assert!(window.simulate_next_frame(cx) > 0);
        panel.update(cx, |p, cx| {
            p.progress = Some(GraphProgress::Relations(24, 43));
            cx.notify();
        });
        window.render_frame(cx);
    });
    vcx.executor().advance_clock(Duration::from_millis(64));
    VisualTestContext::update(vcx, |window, cx| {
        assert!(window.simulate_next_frame(cx) > 0);
        assert!(window.try_find("code-graph-progress").is_some());
    });

    // Loaded graph shows the zero-shift header busy hairline while a background job runs,
    // and center cancel during detail loading cancels only the detail request.
    VisualTestContext::update(vcx, |window, cx| {
        set_reduce_motion_preference(ReduceMotionPreference::Reduce, cx);
        cx.set_reduce_motion(true);
        let uri = pinara_core::path_to_file_uri(&root.join("main.c"));
        let item = pinara_core::code_graph::parse_call_items(&serde_json::json!([{
            "name": "main",
            "kind": 12,
            "uri": uri,
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 10}},
            "selectionRange": {"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 8}}
        }]))
        .unwrap()
        .remove(0);
        panel.update(cx, |p, cx| {
            let mut code_graph = CodeGraph::default();
            code_graph.insert(item, None);
            let layout = code_graph
                .layout(&GraphView::default(), || false)
                .expect("single-node layout");
            p.loading = false;
            p.progress = None;
            p.frame.graph = Arc::new(code_graph);
            p.frame.layout = Arc::new(layout);
            p.debug.fetch = Some(CancelToken::new());
            cx.notify();
        });
        window.render_frame(cx);
        assert!(window.try_find("code-graph-loading").is_none());
        assert!(window.try_find("code-graph-canvas").is_some());
        assert!(window.try_find("code-graph-busy-bar").is_some());

        let seq_token = CancelToken::new();
        panel.update(cx, |p, cx| {
            p.debug.fetch = None;
            p.sequence_cancel = Some(seq_token.clone());
            p.progress = Some(GraphProgress::Sources(3, 10));
            cx.notify();
        });
        window.render_frame(cx);
        assert!(window.try_find("code-graph-loading").is_some());
        assert!(window.try_find("code-graph-busy-bar").is_none());
        window.click("code-graph-cancel", cx);
        assert!(seq_token.is_cancelled());
    });
    vcx.run_until_parked();
    wb.read_with(vcx, |wb, _| assert!(wb.is_code_graph_open()));
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("code-graph-canvas").is_some());
        window.click("code-graph-close", cx);
    });
    vcx.run_until_parked();
    wb.read_with(vcx, |wb, _| assert!(wb.code_graph.is_none()));
    let _ = std::fs::remove_dir_all(&root);
}

fn real_config(root: &Path) -> LspProcessConfig {
    let clangd = std::env::var_os("PINARA_CLANGD").expect("set PINARA_CLANGD");
    LspProcessConfig::new(clangd, root).args([
        "--sync",
        "--background-index=0",
        "--enable-config=0",
        "--pch-storage=memory",
        "--log=error",
    ])
}

fn write_database(root: &Path, files: &[&Path]) {
    let entries = files.iter().map(|file| {
        serde_json::json!({"directory":root, "file":file, "arguments":["clang","-c",file]})
    }).collect::<Vec<_>>();
    std::fs::write(
        root.join("compile_commands.json"),
        serde_json::to_string(&entries).unwrap(),
    )
    .unwrap();
}

fn start_real(wb: &Entity<PinaraWorkbench>, vcx: &mut VisualTestContext, root: &Path) {
    let config = real_config(root);
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.settings_ui.config.lsp_auto_start = false;
            wb.apply_workspace_trust_choice(WorkspaceTrustState::Trusted, false, window, cx);
            wb.set_test_lsp_process_override(Some(config));
            wb.restart_lsp_server(cx);
        });
    });
    pump_until(vcx, 900, |vcx| {
        wb.read_with(vcx, |wb, _| {
            wb.lsp_state.status == LspLifecycleStatus::Ready
        })
    });
}

#[gpui_kit::test]
#[ignore = "requires PINARA_CLANGD with outgoingCalls support"]
fn code_graph_project_to_display_task_and_caller_sites(cx: &mut TestAppContext) {
    let root = unique_test_dir("graph-space 中文");
    let caller = root.join("main.c");
    let display = root.join("display.c");
    std::fs::write(&caller, "void Display_Update(void);\nvoid ReadInput(void) {}\nvoid DisplayTask(void) { ReadInput(); Display_Update(); Display_Update(); }\nint main(void) { DisplayTask(); return 0; }").unwrap();
    std::fs::write(&display, "void Display_Update(void) {}").unwrap();
    write_database(&root, &[&caller, &display]);
    let (wb, vcx) = setup(cx, &root);
    start_real(&wb, vcx, &root);
    click(vcx, "btn-sidebar-code-graph");
    let panel = graph(&wb, vcx);
    ready(&panel, vcx);
    wb.read_with(vcx, |wb, _| {
        assert!(wb.tabs.is_empty(), "scan must not create editor tabs")
    });
    let display_id = panel.read_with(vcx, |panel, _| {
        assert_eq!(panel.frame.layout.edges.len(), 3);
        assert_eq!(panel.frame.layout.nodes.len(), 4);
        panel
            .frame
            .graph
            .nodes()
            .iter()
            .position(|n| n.item.name == "Display_Update")
            .unwrap()
    });
    for (scale, mode) in [
        (1., ThemeMode::Light),
        (1.5, ThemeMode::Dark),
        (2., ThemeMode::Light),
    ] {
        vcx.simulate_scale_factor_change(scale);
        VisualTestContext::update(vcx, |window, cx| {
            Theme::change(mode, None, cx);
            window.render_frame(cx);
            let node = SharedString::from(format!("code-graph-node-{display_id}"));
            let from = window.find("code-graph-canvas").bounds().origin + point(px(16.), px(16.));
            let before = window.find(node.clone()).bounds();
            window.drag(from, from + point(px(18.), px(12.)), cx);
            window.render_frame(cx);
            let after = window.find(node.clone()).bounds();
            assert!(
                (after.left() - before.left() - px(18.)).abs() < px(1.5),
                "{scale}: {before:?} -> {after:?}"
            );
            window.scroll("code-graph-canvas", ScrollDelta::Lines(point(0., 1.)), cx);
            window.render_frame(cx);
            assert!(window.find(node.clone()).bounds().size.width > after.size.width);
            window.click(node, cx);
        });
        panel.read_with(vcx, |panel, _| {
            assert_eq!(panel.frame.selected, Some(display_id))
        });
        click(vcx, "code-graph-fit");
    }
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        let button = window.find("code-graph-root").bounds();
        let modal = window.find("code-graph-modal").bounds();
        assert!(modal.contains(&button.center()), "{modal:?} / {button:?}");
    });
    click(vcx, "code-graph-root");
    ready(&panel, vcx);
    panel.read_with(vcx, |p, _| {
        assert_eq!(p.frame.view.root, Some(0));
        assert_eq!(p.frame.graph.nodes()[1].item.name, "DisplayTask");
        assert_eq!(p.frame.graph.sites((1, 0)).len(), 2);
    });
    VisualTestContext::update(vcx, |window, cx| {
        let caller = window.find("code-graph-node-1").bounds();
        let canvas = window.find("code-graph-canvas").bounds();
        let wire = point(caller.right() + px(16.), caller.center().y);
        let delta = point(px(20.), px(-18.));
        window.drag(wire, wire + delta, cx);
        assert!(
            panel.read(cx).frame.edge.is_none(),
            "dragging a wire must not pick it"
        );
        window.click_at("code-graph-canvas", wire + delta - canvas.origin, cx);
        assert_eq!(panel.read(cx).frame.edge, Some((1, 0)));
        window.press("escape", cx);
        assert!(panel.read(cx).frame.edge.is_none());
    });
    click(vcx, "code-graph-node-1");
    click(vcx, "code-graph-outgoing");
    ready(&panel, vcx);
    panel.read_with(vcx, |p, _| {
        assert!(
            p.frame
                .layout
                .nodes
                .iter()
                .any(|n| p.frame.graph.nodes()[n.id].item.name == "ReadInput")
        )
    });
    click(vcx, "code-graph-edge-1-0");
    pump_until(vcx, 400, |cx| {
        panel.read_with(cx, |p, _| p.snippets.len() == 2)
    });
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        let list = window.find("code-graph-sites").bounds();
        let target = window.find("code-graph-node-0").bounds();
        assert!(!list.contains(&target.center()));
        assert!(list.contains(&window.find("code-graph-site-1").bounds().center()));
    });
    click(vcx, "code-graph-site-1");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |wb, _| {
            wb.active_tab_path() == Some(&caller) && !wb.has_pending_diagnostic_navigation()
        })
    });
    wb.read_with(vcx, |wb, cx| {
        let pos = wb
            .editor_adapter()
            .cursor_lsp_position(LspPositionEncoding::Utf16, cx);
        assert_eq!(pos, LspPosition::new(2, 56));
        assert!(wb.has_suspended_graph());
        assert!(wb.graph_navigation_is_current(panel.entity_id()));
    });
    click(vcx, "btn-return-code-graph");
    wb.read_with(vcx, |wb, _| {
        assert!(!wb.graph_navigation_is_current(panel.entity_id()))
    });
    click(vcx, "code-graph-sites-close");
    click(vcx, "code-graph-back");
    ready(&panel, vcx);
    panel.read_with(vcx, |p, _| {
        assert!(p.is_project_view());
        assert_eq!(p.frame.selected, Some(display_id));
    });
    vcx.simulate_keystrokes("enter");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |wb, _| {
            wb.active_tab_path() == Some(&display) && !wb.has_pending_diagnostic_navigation()
        })
    });
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            assert_eq!(
                wb.editor_adapter()
                    .cursor_lsp_position(LspPositionEncoding::Utf16, cx),
                LspPosition::new(0, 5)
            );
            wb.on_show_call_hierarchy(&ShowCallHierarchy, window, cx);
        });
    });
    let local = graph(&wb, vcx);
    ready(&local, vcx);
    local.read_with(vcx, |p, _| assert_eq!(p.frame.layout.edges.len(), 1));
    click(vcx, "code-graph-paths");
    click(vcx, "code-graph-path-swap");
    click(vcx, "code-graph-node-1");
    click(vcx, "code-graph-path-start");
    ready(&local, vcx);
    local.read_with(vcx, |p, _| assert_eq!(p.current_path(), [1, 0]));
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.editor_adapter().apply_formatted_text(
                "void Display_Update(void) { Display_Update(); }\n".into(),
                window,
                cx,
            )
        });
    });
    pump_until(vcx, 400, |cx| local.read_with(cx, |p, _| p.stale));
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("code-graph-canvas").is_none());
        assert!(window.try_find("code-graph-path-bar").is_none());
        local.update(cx, |p, cx| p.jump(0, window, cx));
        assert!(wb.read(cx).is_code_graph_open());
        window.click("code-graph-refresh", cx);
    });
    let refreshed = graph(&wb, vcx);
    ready(&refreshed, vcx);
    refreshed.read_with(vcx, |p, _| {
        assert_eq!(p.frame.graph.sites((0, 0)).len(), 1);
        assert!(p.paths.is_none());
    });
    assert_eq!(
        std::fs::read_to_string(&display).unwrap(),
        "void Display_Update(void) {}"
    );
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| wb.restart_lsp_server(cx));
        window.render_frame(cx);
    });
    wb.read_with(vcx, |wb, _| assert!(wb.code_graph.is_none()));
    wb.update(vcx, |wb, cx| wb.stop_lsp_server(cx));
    let _ = std::fs::remove_dir_all(root);
}

#[gpui_kit::test]
#[ignore = "requires PINARA_CLANGD with outgoingCalls support"]
fn code_graph_paths_select_candidates_and_return_from_caller(cx: &mut TestAppContext) {
    let root = unique_test_dir("graph-paths");
    let file = root.join("main.c");
    let bridge = "void bridge(void) { sink(); sink(); }";
    let source =
        format!("void sink(void) {{}}\n{bridge}\nvoid start(void) {{ bridge(); sink(); }}");
    std::fs::write(&file, source).unwrap();
    write_database(&root, &[&file]);
    let (wb, vcx) = setup(cx, &root);
    start_real(&wb, vcx, &root);
    click(vcx, "btn-sidebar-code-graph");
    let panel = graph(&wb, vcx);
    ready(&panel, vcx);
    let [start, middle, end] = panel.read_with(vcx, |p, _| {
        ["start", "bridge", "sink"].map(|name| {
            p.frame
                .graph
                .nodes()
                .iter()
                .position(|n| n.item.name == name)
                .unwrap()
        })
    });
    click(vcx, &format!("code-graph-node-{start}"));
    vcx.simulate_keystrokes("p");
    click(vcx, "code-graph-path-end");
    panel.read_with(vcx, |p, _| {
        assert_eq!(
            p.paths.as_ref().unwrap().status(),
            tr!("code_graph.different_endpoints")
        );
    });
    vcx.simulate_keystrokes("ctrl-f s i n k");
    panel.read_with(vcx, |p, _| {
        assert_eq!(p.frame.selected, Some(end));
        assert_eq!(p.paths.as_ref().unwrap().start, Some(start));
    });
    click(vcx, "code-graph-path-end");
    ready(&panel, vcx);
    panel.read_with(vcx, |p, _| {
        assert_eq!(p.current_path(), [start, end]);
        assert_eq!(p.paths.as_ref().unwrap().result.paths.len(), 2);
    });
    click(vcx, "code-graph-path-next");
    panel.read_with(vcx, |p, _| {
        assert_eq!(p.current_path(), [start, middle, end])
    });
    vcx.simulate_keystrokes("pageup");
    panel.read_with(vcx, |p, _| assert_eq!(p.current_path(), [start, end]));
    click(vcx, "code-graph-path-prev");
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        window.click(("code-graph-path-node", 0usize), cx);
        window.press("right", cx);
        assert_eq!(panel.read(cx).frame.selected, Some(middle));
        window.click(("code-graph-path-edge", 2usize), cx);
        assert_eq!(panel.read(cx).frame.edge, Some((middle, end)));
        window.press("down", cx);
        window.press("enter", cx);
    });
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |wb, _| {
            wb.active_tab_path() == Some(&file) && !wb.has_pending_diagnostic_navigation()
        })
    });
    wb.read_with(vcx, |wb, cx| {
        assert!(wb.has_suspended_graph());
        assert_eq!(
            wb.editor_adapter()
                .cursor_lsp_position(LspPositionEncoding::Utf16, cx),
            LspPosition::new(1, bridge.rfind("sink").unwrap() as u32)
        );
    });
    click(vcx, "btn-return-code-graph");
    vcx.simulate_keystrokes("escape");
    panel.read_with(vcx, |p, _| {
        assert!(p.frame.edge.is_none());
        assert_eq!(p.current_path(), [start, middle, end]);
    });
    click(vcx, "code-graph-flow");
    ready(&panel, vcx);
    panel.read_with(vcx, |p, _| {
        assert!(p.current_path().is_empty());
        let flow = p.flow.as_ref().unwrap();
        assert_eq!(flow.graph.nodes[0].text, "bridge");
        assert_eq!(
            flow.graph
                .nodes
                .iter()
                .filter(|n| n.text == "sink()")
                .count(),
            2
        );
    });
    vcx.simulate_keystrokes("down escape");
    panel.read_with(vcx, |p, _| {
        assert_eq!(p.current_path(), [start, middle, end]);
        assert_eq!(p.frame.selected, Some(middle));
    });
    click(vcx, "code-graph-path-swap");
    ready(&panel, vcx);
    panel.read_with(vcx, |p, _| {
        assert!(p.current_path().is_empty());
        assert_eq!(
            p.paths.as_ref().unwrap().status(),
            tr!("code_graph.no_path")
        );
    });
    panel.update(vcx, |p, cx| {
        // Replace a pending search before GPUI can publish the first result.
        p.swap_endpoints(cx);
        p.select(Some(middle), cx);
        p.set_endpoint(false, cx);
    });
    ready(&panel, vcx);
    panel.read_with(vcx, |p, _| assert_eq!(p.current_path(), [start, middle]));
    vcx.simulate_keystrokes("escape");
    panel.read_with(vcx, |p, _| {
        assert!(p.paths.is_none());
        assert_eq!(p.frame.selected, Some(start));
        assert!(p.frame.camera.is_none());
    });
    click(vcx, "code-graph-close");
    wb.update(vcx, |wb, cx| wb.stop_lsp_server(cx));
    let _ = std::fs::remove_dir_all(root);
}

#[gpui_kit::test]
#[ignore = "requires PINARA_CLANGD with textDocument/ast"]
fn code_graph_flow_branches_navigation_refresh_and_cancellation(cx: &mut TestAppContext) {
    use pinara_core::code_graph::{FlowBranch, FlowKind};
    let root = unique_test_dir("graph-flow 中文");
    let file = root.join("logic.c");
    let source = "int choose(int x) {\n    /*😀*/ if (x < 0) return -1;\n    return x;\n}\n";
    std::fs::write(&file, source).unwrap();
    write_database(&root, &[&file]);
    let (wb, vcx) = setup(cx, &root);
    start_real(&wb, vcx, &root);
    click(vcx, "btn-sidebar-code-graph");
    let panel = graph(&wb, vcx);
    ready(&panel, vcx);
    vcx.simulate_keystrokes("ctrl-f c h o o s e tab");
    VisualTestContext::update(vcx, |window, cx| {
        panel.update(cx, |p, cx| {
            p.toggle_flow(window, cx);
            let token = p.flow_cancel.clone().expect("flow request");
            p.toggle_flow(window, cx);
            assert!(token.is_cancelled());
            assert!(!p.showing_flow());
        });
    });
    click(vcx, "code-graph-flow");
    ready(&panel, vcx);
    wb.read_with(vcx, |wb, _| assert!(wb.tabs.is_empty()));
    let (condition, yes, no, negative) = panel.read_with(vcx, |p, cx| {
        let flow = p.flow.as_ref().expect("flow view");
        assert_eq!(flow.selected, Some(0));
        assert_eq!(flow.path, file);
        assert!(flow.search.read(cx).value().is_empty());
        let condition = flow
            .graph
            .nodes
            .iter()
            .position(|n| n.kind == FlowKind::If)
            .unwrap();
        let yes = flow
            .graph
            .edges
            .iter()
            .find(|e| e.branch == FlowBranch::True)
            .unwrap()
            .to;
        let no = flow
            .graph
            .edges
            .iter()
            .position(|e| e.branch == FlowBranch::False)
            .unwrap();
        (condition, yes, no, flow.graph.nodes[yes].position)
    });
    click(vcx, &format!("code-flow-node-{condition}"));
    vcx.simulate_resize(size(px(720.), px(620.)));
    VisualTestContext::update(vcx, |window, cx| {
        crate::language::apply(pinara_core::LanguagePreference::English, cx);
        window.render_frame(cx);
        window.render_frame(cx);
        let modal = window.find("code-graph-modal").bounds();
        for control in [
            "code-graph-flow-back",
            "code-graph-source",
            "code-graph-close",
        ] {
            assert!(modal.contains(&window.find(control).bounds().center()));
        }
        crate::language::apply(pinara_core::LanguagePreference::Chinese, cx);
    });
    vcx.simulate_resize(size(px(1280.), px(800.)));
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        window.click(("code-flow-branch", no), cx);
        let flow = panel.read(cx).flow.as_ref().unwrap();
        assert_eq!(flow.selected, Some(flow.graph.edges[no].to));
        window.render_frame(cx);
        window.click(
            SharedString::from(format!("code-flow-node-{condition}")),
            cx,
        );
        window.render_frame(cx);
        window.click(("code-flow-step", yes), cx);
        assert_eq!(panel.read(cx).active_selection(), Some(yes));
        window.render_frame(cx);
        window.double_click(SharedString::from(format!("code-flow-node-{yes}")), cx);
    });
    pump_until(vcx, 500, |cx| {
        wb.read_with(cx, |wb, _| {
            wb.active_tab_path() == Some(&file) && !wb.has_pending_diagnostic_navigation()
        })
    });
    wb.read_with(vcx, |wb, cx| {
        assert!(wb.has_suspended_graph());
        let encoding = panel.read(cx).context.encoding;
        assert_eq!(
            wb.editor_adapter().cursor_lsp_position(encoding, cx),
            negative
        );
    });
    click(vcx, "btn-return-code-graph");
    panel.read_with(vcx, |p, _| assert_eq!(p.active_selection(), Some(yes)));
    vcx.simulate_keystrokes("ctrl-f r e t u r n");
    panel.read_with(vcx, |p, _| assert_eq!(p.search_matches.len(), 2));
    vcx.simulate_keystrokes("tab escape");
    panel.read_with(vcx, |p, cx| {
        assert!(!p.showing_flow());
        assert_eq!(p.active_selection(), Some(0));
        assert_eq!(p.search.read(cx).value().as_ref(), "choose");
        assert_eq!(p.search_matches, [0]);
    });
    vcx.simulate_keystrokes("f");
    ready(&panel, vcx);
    VisualTestContext::update(vcx, |window, cx| {
        assert!(panel.read(cx).flow.is_some());
        wb.update(cx, |wb, cx| {
            wb.editor_adapter().apply_formatted_text(
                "int choose(int x) { while (x) --x; return 5; }\n\
                 #define TWICE(x) x++; x++\n\
                 int wrapped(int x) { TWICE(x); return x; }\n"
                    .into(),
                window,
                cx,
            )
        });
    });
    pump_until(vcx, 400, |cx| panel.read_with(cx, |p, _| p.stale));
    VisualTestContext::update(vcx, |window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("code-graph-canvas").is_none());
        panel.update(cx, |p, cx| p.jump(yes, window, cx));
        assert!(wb.read(cx).is_code_graph_open());
        window.click("code-graph-refresh", cx);
    });
    let panel = graph(&wb, vcx);
    ready(&panel, vcx);
    click(vcx, "code-graph-node-0");
    click(vcx, "code-graph-flow");
    ready(&panel, vcx);
    panel.read_with(vcx, |p, _| {
        let nodes = &p.flow.as_ref().unwrap().graph.nodes;
        assert!(nodes.iter().any(|n| n.kind == FlowKind::Loop));
        assert!(nodes.iter().any(|n| n.text == "return 5"));
        assert!(!nodes.iter().any(|n| n.kind == FlowKind::If));
    });
    assert_eq!(std::fs::read_to_string(&file).unwrap(), source);
    click(vcx, "code-graph-flow-back");
    vcx.simulate_keystrokes("ctrl-f w r a p p e d tab f");
    ready(&panel, vcx);
    panel.read_with(vcx, |p, _| {
        assert!(!p.showing_flow());
        let id = p.active_selection().unwrap();
        assert_eq!(p.frame.graph.nodes()[id].item.name, "wrapped");
    });
    wb.read_with(vcx, |wb, _| {
        let expected = tr!(
            "code_graph.query_failed",
            reason = tr!("code_graph.flow_unsupported")
        );
        assert_eq!(wb.notices.latest_error(), Some(expected.as_str()));
    });
    click(vcx, "code-graph-close");
    wb.update(vcx, |wb, cx| wb.stop_lsp_server(cx));
    let _ = std::fs::remove_dir_all(root);
}

#[gpui_kit::test]
#[ignore = "requires PINARA_CLANGD with outgoingCalls support"]
fn code_graph_queued_siblings_paging_refresh_and_cancellation(cx: &mut TestAppContext) {
    use CallDirection::Outgoing;
    let root = unique_test_dir("graph-many");
    let file = root.join("main.c");
    let mut text = String::from("void from_a(void) {}\nvoid A(void) { from_a(); }\n");
    for i in 0..15 {
        text.push_str(&format!("void leaf{i}(void) {{}}\n"));
    }
    text.push_str("void B(void) {");
    for i in 0..15 {
        text.push_str(&format!(" leaf{i}();"));
    }
    text.push_str(" }\nvoid root_task(void) { A(); B(); }\n");
    std::fs::write(&file, &text).unwrap();
    write_database(&root, &[&file]);
    let (wb, vcx) = setup(cx, &root);
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.settings_ui.config.lsp_auto_start = false;
            wb.apply_workspace_trust_choice(WorkspaceTrustState::Trusted, false, window, cx);
            wb.set_test_lsp_process_override(Some(real_config(&root)));
        });
    });
    click(vcx, "btn-sidebar-code-graph");
    graph(&wb, vcx).read_with(vcx, |panel, _| {
        assert!(matches!(panel.blocked, Some((_, Recovery::Start))))
    });
    click(vcx, "code-graph-recover");
    pump_until(vcx, 1200, |vcx| {
        wb.read_with(vcx, |wb, _| {
            wb.code_graph.as_ref().is_some_and(|g| !g.waiting)
        })
    });
    let panel = graph(&wb, vcx);
    ready(&panel, vcx);
    VisualTestContext::update(vcx, |window, cx| {
        window.press("ctrl-f", cx);
        window.input("root_task", cx);
    });
    vcx.run_until_parked();
    panel.read_with(vcx, |p, _| {
        assert_eq!(p.search_matches.len(), 1);
        assert_eq!(p.frame.selected, p.search_matches.first().copied());
    });
    click(vcx, "code-graph-root");
    ready(&panel, vcx);
    let (a, b) = panel.update(vcx, |p, cx| {
        let get = |name: &str| {
            p.frame
                .graph
                .nodes()
                .iter()
                .position(|n| n.item.name == name)
                .unwrap()
        };
        let (a, b) = (get("A"), get("B"));
        // All three actions happen before the event loop can deliver the first reply.
        p.toggle((a, Outgoing), cx);
        p.toggle((b, Outgoing), cx);
        assert!(p.busy((a, Outgoing)) && p.busy((b, Outgoing)));
        p.toggle((a, Outgoing), cx);
        assert!(!p.busy((a, Outgoing)) && p.busy((b, Outgoing)));
        p.select(Some(b), cx);
        (a, b)
    });
    ready(&panel, vcx);
    panel.read_with(vcx, |p, _| {
        assert!(!p.frame.view.expanded.contains_key(&(a, Outgoing)));
        assert!(!p.frame.loaded.contains(&(a, Outgoing)));
        assert!(p.frame.loaded.contains(&(b, Outgoing)));
        assert_eq!(p.frame.layout.hidden[&(b, Outgoing)], 3);
        assert_eq!(p.frame.layout.nodes.len(), 3 + BRANCH_PAGE);
        assert!(
            !p.frame
                .layout
                .nodes
                .iter()
                .any(|n| p.frame.graph.nodes()[n.id].item.name == "from_a")
        );
    });
    VisualTestContext::update(vcx, |window, cx| {
        let id = SharedString::from(format!("code-graph-node-{b}"));
        let bounds = window.find(id).bounds();
        assert!(
            window
                .find("code-graph-canvas")
                .bounds()
                .contains(&bounds.center())
        );
        window.click(("code-graph-more", Outgoing as usize), cx);
    });
    ready(&panel, vcx);
    panel.read_with(vcx, |p, _| {
        assert_eq!(p.frame.layout.nodes.len(), 18);
        assert!(p.frame.layout.hidden.is_empty());
    });
    click(vcx, "code-graph-outgoing");
    ready(&panel, vcx);
    panel.read_with(vcx, |p, _| assert_eq!(p.frame.layout.nodes.len(), 3));
    click(vcx, "code-graph-paths");
    ready(&panel, vcx);
    let hidden = panel.read_with(vcx, |p, _| {
        assert_eq!(p.frame.layout.nodes.len(), 18);
        assert_eq!(p.paths.as_ref().unwrap().start, Some(b));
        p.frame
            .graph
            .nodes()
            .iter()
            .position(|n| n.item.name == "leaf14")
            .unwrap()
    });
    click(vcx, &format!("code-graph-node-{hidden}"));
    vcx.simulate_keystrokes("t");
    ready(&panel, vcx);
    panel.read_with(vcx, |p, _| assert_eq!(p.current_path(), [b, hidden]));
    click(vcx, "code-graph-paths");
    panel.read_with(vcx, |p, _| {
        assert_eq!(p.frame.layout.nodes.len(), 3);
        assert_eq!(p.frame.selected, Some(b));
        assert!(!p.frame.view.expanded.contains_key(&(b, Outgoing)));
    });
    click(vcx, "code-graph-project");
    let scanning = graph(&wb, vcx);
    click(vcx, "code-graph-close");
    scanning.read_with(vcx, |p, _| assert!(p.context.cancel.is_cancelled()));
    pump_until(vcx, 600, |vcx| {
        wb.read_with(vcx, |wb, _| wb.code_graph.is_none())
    });
    wb.update(vcx, |wb, cx| wb.stop_lsp_server(cx));
    let _ = std::fs::remove_dir_all(root);
}
