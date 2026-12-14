use super::*;
use pinara_core::TaskId;
use pinara_engine::debug::{
    BoundBreakpoint, BreakpointCommand, BreakpointEdit, DebugEvent, DebugState, FrameContext,
    SourceLine, StackFrame, StopId, StopOverview,
};

pub(super) const SOURCE: &str = "static void DrawIcon(void) {}
static int ReadInput(void) { return 1; }

static void Display_Update(void) {
    if (ReadInput()) {
        DrawIcon();
    }
}

static void DisplayTask(void) {
    Display_Update();
}

int main(void) {
    DisplayTask();
    return 0;
}
";

fn line(path: &Path, line: u32) -> SourceLine {
    SourceLine {
        path: path.to_owned(),
        line,
    }
}

fn frame(level: u32, name: &str, source: Option<SourceLine>) -> StackFrame {
    StackFrame {
        level,
        function: Some(name.into()),
        address: None,
        source,
    }
}

fn stop(generation: u64) -> StopId {
    StopId {
        session: TaskId(7),
        generation,
    }
}

fn overview(generation: u64, frames: Vec<StackFrame>) -> DebugEvent {
    DebugEvent::Overview(
        stop(generation),
        StopOverview {
            thread_id: Some("3".into()),
            frames: Ok(frames),
            registers: Ok(Vec::new()),
        },
    )
}

pub(super) fn halt(
    wb: &mut PinaraWorkbench,
    window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) {
    let path = wb.workspace_root_path().unwrap().join("main.c");
    let source = line(&path, 6);
    for event in [
        DebugEvent::State(DebugState::Halted),
        DebugEvent::Stopped {
            stop: stop(1),
            source: Some(source.clone()),
            reason: "breakpoint-hit".into(),
        },
        overview(
            1,
            vec![
                frame(0, "Display_Update", Some(source.clone())),
                frame(1, "DisplayTask", Some(line(&path, 11))),
                frame(2, "main", Some(line(&path, 15))),
            ],
        ),
        DebugEvent::Breakpoint(
            BreakpointCommand {
                requested: line(&path, 2),
                edit: BreakpointEdit::Bind,
                number: None,
            },
            Ok(Some(BoundBreakpoint {
                number: 9,
                actual: source,
            })),
        ),
        DebugEvent::Breakpoint(
            BreakpointCommand {
                requested: line(&path, 1),
                edit: BreakpointEdit::Disable,
                number: None,
            },
            Ok(None),
        ),
    ] {
        wb.test_graph_debug_event(event, window, cx);
    }
}

fn setup_debug<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
) -> (Entity<PinaraWorkbench>, &'a mut VisualTestContext) {
    let main = root.join("main.c");
    let other = root.join("other.c");
    std::fs::write(&main, SOURCE).unwrap();
    std::fs::write(&other, "static void Display_Update(void) {\n\n\n\n\n}\n").unwrap();
    write_database(root, &[&main, &other]);
    let (wb, vcx) = setup(cx, root);
    start_real(&wb, vcx, root);
    (wb, vcx)
}

fn node(panel: &GraphPanel, name: &str) -> NodeId {
    panel
        .frame
        .graph
        .nodes()
        .iter()
        .position(|n| n.item.name == name && n.item.path.ends_with("main.c"))
        .unwrap()
}

#[gpui_kit::test]
#[ignore = "requires PINARA_CLANGD with outgoingCalls support"]
fn code_graph_follows_halted_thread_and_navigates_actual_frame_lines(cx: &mut TestAppContext) {
    let root = unique_test_dir("graph-debug 中文");
    crate::app::flash::tests::write_device_test_presets(&root);
    std::fs::write(
        root.join("CMakeLists.txt"),
        "cmake_minimum_required(VERSION 3.22)\nproject(graph C)\nadd_executable(firmware main.c other.c)\n",
    )
    .unwrap();
    let (wb, vcx) = setup_debug(cx, &root);
    let finished = wb.update(vcx, |w, _| w.test_graph_debug_snapshot(&root));
    click(vcx, "btn-sidebar-code-graph");
    let panel = graph(&wb, vcx);
    ready(&panel, vcx);
    vcx.update(|window, cx| wb.update(cx, |wb, cx| halt(wb, window, cx)));
    ready(&panel, vcx);
    let [display, caller, main, icon] = panel.read_with(vcx, |p, _| {
        let ids = ["Display_Update", "DisplayTask", "main", "DrawIcon"].map(|s| node(p, s));
        let [display, caller, main, icon] = ids;
        assert_eq!(p.frame.selected, Some(display));
        assert_eq!(p.debug.data.thread_id.as_deref(), Some("3"));
        assert_eq!(
            p.debug.levels,
            BTreeMap::from([(0, display), (1, caller), (2, main)])
        );
        assert_eq!(
            p.debug.edges,
            HashSet::from([(caller, display), (main, caller)])
        );
        assert_eq!(
            p.debug.marks.len(),
            4,
            "duplicate name in other.c must not match"
        );
        assert_eq!(p.debug.frame_line(display), Some(6));
        assert_eq!(p.debug.frame_line(caller), Some(11));
        assert_eq!(p.debug.frame_line(main), Some(15));
        assert_eq!(p.debug.marks[&display].breakpoints, [0]);
        assert_eq!(p.debug.marks[&icon].breakpoints, [1]);
        assert!(p.debug.data.breakpoints[0].is_bound());
        assert!(!p.debug.data.breakpoints[1].is_bound());
        ids
    });
    vcx.update(|window, cx| {
        assert!(
            wb.read(cx).tabs.is_empty(),
            "an open graph must keep focus at a new stop"
        );
        window.find(("code-graph-stack-mark", display));
        window.find(("code-graph-breakpoint-mark", display));
        window.find(("code-graph-breakpoint-mark", icon));
        window.click(("code-graph-frame", 1usize), cx);
        assert_eq!(wb.read(cx).graph_debug().current.unwrap().level, 1);
        assert_eq!(panel.read(cx).frame.selected, Some(caller));
        window.render_frame(cx);
        window.click(SharedString::from(format!("code-graph-node-{main}")), cx);
        assert_eq!(panel.read(cx).frame.selected, Some(main));
        window.press("d", cx);
        assert_eq!(panel.read(cx).frame.selected, Some(caller));
        window.render_frame(cx);
        let canvas = window.find("code-graph-canvas").bounds();
        let card = window
            .find(SharedString::from(format!("code-graph-node-{caller}")))
            .bounds();
        assert!((canvas.center().x - card.center().x).abs() < px(1.));
        window.click("code-graph-debug-source", cx);
    });
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |wb, cx| {
            wb.has_suspended_graph()
                && wb.active_tab_path() == Some(&root.join("main.c"))
                && wb.editor_adapter().cursor_position(cx).line == 10
        })
    });
    click(vcx, "btn-return-code-graph");
    panel.update(vcx, |p, cx| {
        assert_eq!(p.frame.selected, Some(caller));
        p.reroot(caller, cx);
        // A user can press D before the focused layout has arrived.
        assert!(p.debug.current_node().is_none());
        p.center_debug_frame(cx);
        assert_eq!(p.frame.selected, p.frame.view.root);
    });
    ready(&panel, vcx);
    panel.read_with(vcx, |p, _| {
        assert_eq!(
            p.debug.levels[&0],
            node(p, "Display_Update"),
            "resolve indexed neighbor body"
        );
        assert_eq!(p.debug.levels[&2], node(p, "main"));
    });
    click(vcx, "code-graph-back");
    ready(&panel, vcx);
    click(vcx, "code-graph-flow");
    ready(&panel, vcx);
    panel.read_with(vcx, |p, _| {
        let flow = p.flow.as_ref().unwrap();
        assert_eq!(p.debug.levels.len(), 1);
        assert_eq!(flow.selected, Some(p.debug.levels[&1]));
        assert_eq!(flow.graph.nodes[p.debug.levels[&1]].position.line, 10);
        assert!(p.debug.edges.is_empty());
    });
    click(vcx, "code-graph-flow-back");
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.test_graph_debug_event(DebugEvent::State(DebugState::Running), window, cx);
            w.test_graph_debug_event(
                overview(
                    1,
                    vec![frame(0, "main", Some(line(&root.join("main.c"), 15)))],
                ),
                window,
                cx,
            );
        });
        window.render_frame(cx);
        assert!(window.try_find("code-graph-debug").is_none());
        assert!(panel.read(cx).debug.levels.is_empty());
        assert!(panel.read(cx).debug.edges.is_empty());
        window.find(("code-graph-breakpoint-mark", display));
        wb.update(cx, |w, cx| {
            w.debug_panel
                .record_source_change(&root.join("main.c"), finished + 1);
            w.sync_graph_debug(cx);
        });
        assert!(
            panel.read(cx).debug.marks.is_empty(),
            "the running image has stale lines"
        );
        wb.update(cx, |w, cx| {
            w.test_graph_debug_event(DebugEvent::State(DebugState::Disconnected), window, cx)
        });
        let p = panel.read(cx);
        assert!(!p.debug.marks.contains_key(&display));
        assert!(!p.debug.data.breakpoints[0].is_bound());
        assert!(p.debug.marks.contains_key(&node(p, "ReadInput")));
    });
    wb.update(vcx, |wb, cx| wb.stop_lsp_server(cx));
    let _ = std::fs::remove_dir_all(root);
}

#[gpui_kit::test]
#[ignore = "requires PINARA_CLANGD with outgoingCalls support"]
fn code_graph_paused_before_open_handles_recursion_gaps_and_new_stops(cx: &mut TestAppContext) {
    let root = unique_test_dir("graph-debug-paused");
    let (wb, vcx) = setup_debug(cx, &root);
    let path = root.join("main.c");
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            halt(w, window, cx);
            w.open_results_tab(crate::panels::build_output::ResultsTab::Debug, cx);
        })
    });
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |wb, _| wb.active_tab_path() == Some(&path))
    });
    click(vcx, "debug-frame-graph");
    let panel = graph(&wb, vcx);
    ready(&panel, vcx);
    panel.read_with(vcx, |p, _| {
        assert_eq!(p.frame.selected, Some(node(p, "Display_Update")))
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.test_graph_debug_event(
                DebugEvent::Stopped {
                    stop: stop(3),
                    source: Some(line(&path, 11)),
                    reason: "end-stepping-range".into(),
                },
                window,
                cx,
            );
        });
        let p = panel.read(cx);
        let caller = node(p, "DisplayTask");
        assert_eq!(p.frame.selected, Some(caller));
        assert_eq!(p.debug.levels, BTreeMap::from([(0, caller)]));
        wb.update(cx, |w, cx| {
            w.test_graph_debug_event(
                overview(
                    3,
                    vec![
                        frame(0, "DisplayTask", Some(line(&path, 11))),
                        frame(1, "DisplayTask", Some(line(&path, 11))),
                        frame(2, "main", None),
                        frame(3, "main", Some(line(&path, 15))),
                        frame(4, "Display_Update", Some(line(&root.join("missing.c"), 6))),
                    ],
                ),
                window,
                cx,
            );
        });
        assert_eq!(panel.read(cx).debug.marks[&caller].levels, [0, 1]);
        assert!(
            panel.read(cx).debug.edges.is_empty(),
            "never bridge gaps or invent a recursive edge"
        );
        assert_eq!(panel.read(cx).debug.levels.len(), 3);
        panel.update(cx, |p, cx| {
            p.choose_debug_frame(
                FrameContext {
                    stop: stop(1),
                    level: 2,
                },
                cx,
            )
        });
        assert_eq!(wb.read(cx).graph_debug().current.unwrap().level, 0);
        window.render_frame(cx);
        window.click(("code-graph-frame", 2usize), cx);
        assert_eq!(wb.read(cx).graph_debug().current.unwrap().level, 2);
        window.render_frame(cx);
        window.find("code-graph-debug-status");
        window.click("code-graph-debug-source", cx);
        assert!(
            wb.read(cx).is_code_graph_open(),
            "missing source must not jump to an unrelated main"
        );
        wb.update(cx, |w, cx| {
            w.test_graph_debug_event(DebugEvent::State(DebugState::Idle), window, cx)
        });
        window.render_frame(cx);
        assert!(window.try_find("code-graph-debug").is_none());
    });
    wb.update(vcx, |wb, cx| wb.stop_lsp_server(cx));
    let _ = std::fs::remove_dir_all(root);
}
