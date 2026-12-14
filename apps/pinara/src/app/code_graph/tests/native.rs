//! Opt-in Windows acceptance. Run in a separate test process with a real renderer.
//! All generated translation units and app settings are confined to the test directory.
use super::*;
use gpui_kit::{
    AnyWindowHandle, AsyncApp, InputEvent as _, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, WindowOptions,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

fn prepare_sample(dir: &Path, sample: &str) -> (PathBuf, PathBuf, usize) {
    if sample == "led" {
        let root = pinara_core::strip_windows_verbatim_prefix(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/projects/stm32f103_led")
                .canonicalize()
                .unwrap(),
        );
        return (root.clone(), root.join("build/Debug"), 4);
    }
    let (text, expected) = if sample == "debug" {
        (paused::SOURCE.to_owned(), 5)
    } else if sample == "sequence" {
        (sequence::QUEUE_EXAMPLE.to_owned(), 10)
    } else if sample == "100" {
        let mut text = String::new();
        for row in 0..10 {
            text.push_str(&format!("void output_{row}(void) {{}}\n"));
            for col in 1..10 {
                let callee = if col == 1 {
                    format!("output_{row}")
                } else {
                    format!("task_{row}_{}", col - 1)
                };
                text.push_str(&format!("void task_{row}_{col}(void) {{ {callee}(); }}\n"));
            }
        }
        (text, 100)
    } else {
        assert_eq!(sample, "display");
        ("void DrawText(void) {}\nvoid DrawIcon(void) {}\nint ready;\nvoid Display_Update(void) {\n    if (!ready) {\n        DrawIcon();\n        return;\n    }\n    DrawText();\n}\nvoid ReadInput(void) {}\nvoid DisplayTask(void) { ReadInput(); Display_Update(); Display_Update(); }\nvoid ParseFrame(void) {}\nvoid RxTask(void) { ParseFrame(); }\nint main(void) { RxTask(); DisplayTask(); return 0; }".to_string(),8)
    };
    let root = dir.join("Display");
    std::fs::create_dir(&root).unwrap();
    let file = root.join("main.c");
    std::fs::write(&file, text).unwrap();
    let commands =
        serde_json::json!([{"directory":root,"file":file,"arguments":["clang","-c",file]}]);
    std::fs::write(root.join("compile_commands.json"), commands.to_string()).unwrap();
    (root.clone(), root, expected)
}

async fn until(cx: &mut AsyncApp, mut done: impl FnMut(&mut gpui_kit::App) -> bool) {
    let start = Instant::now();
    while !cx.update(&mut done) {
        assert!(
            start.elapsed() < Duration::from_secs(45),
            "graph acceptance timed out"
        );
        cx.background_executor()
            .timer(Duration::from_millis(2))
            .await;
    }
}

fn p95(mut values: Vec<Duration>) -> Duration {
    values.sort_unstable();
    values[(values.len() * 95).div_ceil(100) - 1]
}

fn drag_frames(handle: AnyWindowHandle, cx: &mut AsyncApp) -> Duration {
    handle
        .update(cx, |_, window, cx| {
            let pos = window.find("code-graph-canvas").bounds().origin + point(px(6.), px(6.));
            let modifiers = window.modifiers();
            let button = MouseButton::Left;
            window.dispatch_event(
                MouseDownEvent {
                    button,
                    position: pos,
                    modifiers,
                    click_count: 1,
                    first_mouse: false,
                }
                .to_platform_input(),
                cx,
            );
            let mut frames = Vec::new();
            for frame in 0..120 {
                let position = pos + point(px(if frame % 2 == 0 { 3. } else { 0. }), px(0.));
                let start = Instant::now();
                window.dispatch_event(
                    MouseMoveEvent {
                        position,
                        pressed_button: Some(button),
                        modifiers,
                    }
                    .to_platform_input(),
                    cx,
                );
                window.render_frame(cx);
                frames.push(start.elapsed());
            }
            window.dispatch_event(
                MouseUpEvent {
                    button,
                    position: pos,
                    modifiers,
                    click_count: 1,
                }
                .to_platform_input(),
                cx,
            );
            p95(frames)
        })
        .unwrap()
}

async fn measure_focus(handle: AnyWindowHandle, wb: &Entity<PinaraWorkbench>, cx: &mut AsyncApp) {
    handle
        .update(cx, |_, window, cx| {
            let panel = wb.read(cx).code_graph.as_ref().unwrap().panel.read(cx);
            let id = panel
                .frame
                .graph
                .nodes()
                .iter()
                .position(|node| node.item.name == "main")
                .unwrap();
            window.double_click(SharedString::from(format!("code-graph-node-{id}")), cx);
        })
        .unwrap();
    until(cx, |cx| {
        wb.read(cx)
            .active_tab_path()
            .is_some_and(|p| p.ends_with("main.c"))
            && !wb.read(cx).has_pending_diagnostic_navigation()
    })
    .await;
    let mut times = Vec::new();
    for i in 0..=30 {
        let timer = Instant::now();
        handle
            .update(cx, |_, window, cx| {
                wb.update(cx, |wb, cx| {
                    wb.on_show_call_hierarchy(&ShowCallHierarchy, window, cx)
                });
            })
            .unwrap();
        until(cx, |cx| {
            let p = wb.read(cx).code_graph.as_ref().unwrap().panel.read(cx);
            assert!(p.blocked.is_none(), "{:?}", p.blocked);
            !p.any_busy()
        })
        .await;
        handle
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                window.render_frame(cx);
                let panel = wb.read(cx).code_graph.as_ref().unwrap().panel.read(cx);
                assert_eq!(panel.frame.layout.edges.len(), 2);
                window.find("code-graph-node-0");
            })
            .unwrap();
        if i > 0 {
            times.push(timer.elapsed());
        }
        if i < 30 {
            handle
                .update(cx, |_, window, cx| window.click("code-graph-close", cx))
                .unwrap();
        }
    }
    eprintln!("n=30 main focused P95 {:?}", p95(times));
    handle
        .update(cx, |_, window, cx| {
            let panel = wb.read(cx).code_graph.as_ref().unwrap().panel.read(cx);
            let edge = panel
                .frame
                .layout
                .edges
                .iter()
                .find(|e| panel.frame.graph.sites(e.id).len() == 2)
                .unwrap()
                .id;
            window.click(
                SharedString::from(format!("code-graph-edge-{}-{}", edge.0, edge.1)),
                cx,
            );
        })
        .unwrap();
    until(cx, |cx| {
        wb.read(cx)
            .code_graph
            .as_ref()
            .unwrap()
            .panel
            .read(cx)
            .snippets
            .len()
            == 2
    })
    .await;
}

#[test]
#[ignore = "run separately on Windows with PINARA_CLANGD, PINARA_GRAPH_SAMPLE and a display"]
fn code_graph_native_release() {
    let dir = unique_test_dir("native-graph");
    let sample = std::env::var("PINARA_GRAPH_SAMPLE").unwrap_or_else(|_| "display".into());
    let (root, db, expected) = prepare_sample(&dir, &sample);
    let sequence_sample = sample == "sequence";
    let debug_sample = sample == "debug";
    let mut cfg = real_config(&root);
    cfg.args
        .push(format!("--compile-commands-dir={}", db.display()).into());
    if sample == "led" {
        let driver = std::env::var("PINARA_ARM_GCC").expect("set PINARA_ARM_GCC");
        cfg.args.push(format!("--query-driver={driver}").into());
    }
    let config_dir = dir.join("config");
    let frames = Rc::new(RefCell::new(Vec::new()));
    let captured = frames.clone();
    let runtime = EngineRuntime::new().unwrap();
    gpui_kit::application()
        .with_assets(crate::icons::PinaraAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            crate::icons::install_icon_resolver(cx);
            crate::ui::init_theme(ThemeMode::Light, cx);
            crate::app::bind_shortcuts(cx);
            set_reduce_motion_preference(ReduceMotionPreference::Reduce, cx);
            let request = gpui_kit::open_window(
                WindowOptions {
                    show: false,
                    focus: false,
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    cx.new(|cx| {
                        PinaraWorkbench::new_with_config(
                            runtime,
                            Some(root),
                            None,
                            WorkbenchConfig {
                                config_dir: Some(config_dir),
                                auto_probe_tools_on_startup: false,
                                ..Default::default()
                            },
                            window,
                            cx,
                        )
                    })
                },
            );
            cx.spawn(async move |cx| {
                let (handle, wb) = request.await.unwrap();
                handle
                    .update(cx, |_, window, _| window.resize(size(px(1360.), px(860.))))
                    .unwrap();
                until(cx, |cx| {
                    let wb = wb.read(cx);
                    wb.settings_ui.config_loaded
                        && wb.is_workspace_trust_modal_open()
                        && !wb.is_cmake_inspecting()
                })
                .await;
                let boot = Instant::now();
                handle
                    .update(cx, |_, window, cx| {
                        wb.update(cx, |wb, cx| {
                            wb.settings_ui.config.lsp_auto_start = false;
                            wb.apply_workspace_trust_choice(
                                WorkspaceTrustState::Trusted,
                                false,
                                window,
                                cx,
                            );
                            wb.set_test_lsp_process_override(Some(cfg));
                            wb.restart_lsp_server(cx);
                            wb.lsp_state.bound_compile_commands_dir = Some(db);
                        });
                        window.render_frame(cx);
                    })
                    .unwrap();
                until(cx, |cx| {
                    wb.read(cx).lsp_state.status == LspLifecycleStatus::Ready
                })
                .await;
                eprintln!("clangd ready {:?}", boot.elapsed());
                handle
                    .update(cx, |_, window, cx| {
                        window.render_frame(cx);
                        if window.try_find("dismiss-notice-1").is_some() {
                            window.click("dismiss-notice-1", cx);
                        }
                    })
                    .unwrap();
                let mut opens = Vec::new();
                let mut draws = Vec::new();
                let repeats = if expected == 4 { 30 } else { 1 };
                for i in 0..=repeats {
                    let start = Instant::now();
                    handle
                        .update(cx, |_, window, cx| {
                            window.click("btn-sidebar-code-graph", cx);
                        })
                        .unwrap();
                    until(cx, |cx| {
                        let overlay = wb
                            .read(cx)
                            .code_graph
                            .as_ref()
                            .expect("sidebar opens graph");
                        let panel = overlay.panel.read(cx);
                        assert!(panel.blocked.is_none(), "{:?}", panel.blocked);
                        !panel.any_busy()
                    })
                    .await;
                    let ready = start.elapsed();
                    let draw = Instant::now();
                    handle
                        .update(cx, |_, window, cx| {
                            window.render_frame(cx);
                            window.render_frame(cx);
                            let panel = wb.read(cx).code_graph.as_ref().unwrap().panel.read(cx);
                            assert_eq!(panel.frame.layout.nodes.len(), expected);
                            let canvas = window.find("code-graph-canvas").bounds();
                            for node in &panel.frame.layout.nodes {
                                let card = window
                                    .find(SharedString::from(format!(
                                        "code-graph-node-{}",
                                        node.id
                                    )))
                                    .bounds();
                                assert!(
                                    canvas.contains(&card.center()),
                                    "node {} clipped",
                                    node.id
                                );
                            }
                        })
                        .unwrap();
                    if i == 0 {
                        eprintln!("cold graph {:?}, ready {ready:?}", start.elapsed());
                    } else {
                        opens.push(start.elapsed());
                        draws.push(draw.elapsed());
                    }
                    if i < repeats {
                        handle
                            .update(cx, |_, window, cx| window.click("code-graph-close", cx))
                            .unwrap();
                    }
                }
                eprintln!(
                    "n={repeats} warm graph P95 {:?}, two frames + hit targets P95 {:?}",
                    p95(opens),
                    p95(draws)
                );
                if sequence_sample {
                    handle
                        .update(cx, |_, window, cx| window.click("code-graph-sequence", cx))
                        .unwrap();
                    until(cx, |cx| {
                        !wb.read(cx)
                            .code_graph
                            .as_ref()
                            .unwrap()
                            .panel
                            .read(cx)
                            .any_busy()
                    })
                    .await;
                }
                if debug_sample {
                    handle
                        .update(cx, |_, window, cx| {
                            wb.update(cx, |wb, cx| paused::halt(wb, window, cx));
                            window.render_frame(cx);
                            window.render_frame(cx);
                            window.click(("code-graph-frame", 1usize), cx);
                            assert_eq!(wb.read(cx).graph_debug().current.unwrap().level, 1);
                            window.render_frame(cx);
                            window.click(("code-graph-frame", 0usize), cx);
                        })
                        .unwrap();
                }
                for (mode, suffix) in [(ThemeMode::Light, "light"), (ThemeMode::Dark, "dark")] {
                    let image = handle
                        .update(cx, |_, window, cx| {
                            Theme::change(mode, None, cx);
                            window.render_frame(cx);
                            window.render_frame(cx);
                            if debug_sample {
                                let panel = wb.read(cx).code_graph.as_ref().unwrap().panel.read(cx);
                                let id = panel.debug.levels[&0];
                                assert_eq!(panel.frame.selected, Some(id));
                                assert_eq!(panel.debug.edges.len(), 2);
                                let canvas = window.find("code-graph-canvas").bounds();
                                for &frame in panel.debug.levels.values() {
                                    let bounds = window
                                        .find(SharedString::from(format!(
                                            "code-graph-node-{frame}"
                                        )))
                                        .bounds();
                                    assert!(
                                        bounds.left() >= canvas.left()
                                            && bounds.right() <= canvas.right()
                                    );
                                }
                                let card = window
                                    .find(SharedString::from(format!("code-graph-node-{id}")))
                                    .bounds();
                                for mark in ["code-graph-breakpoint-mark", "code-graph-stack-mark"]
                                {
                                    assert!(
                                        card.contains(&window.find((mark, id)).bounds().center())
                                    );
                                }
                            }
                            if sequence_sample {
                                let panel = wb.read(cx).code_graph.as_ref().unwrap().panel.clone();
                                let sequence = panel.read(cx).sequence.as_ref().unwrap();
                                assert_eq!(sequence.graph.links.len(), 5);
                                let rect = window.find("code-graph-canvas").bounds();
                                for node in &sequence.layout.nodes {
                                    let card = window.find(SharedString::from(format!(
                                        "code-sequence-node-{}",
                                        node.id
                                    )));
                                    assert!(rect.contains(&card.bounds().center()));
                                }
                                let (index, link) = sequence
                                    .graph
                                    .links
                                    .iter()
                                    .enumerate()
                                    .find(|(_, l)| l.symbol == "displayQueue")
                                    .unwrap();
                                let (from, to) = (link.from, link.to);
                                window.click(("code-sequence-link", index), cx);
                                assert_eq!(panel.read(cx).active_selection(), Some(from));
                                window.render_frame(cx);
                                window.click(("code-sequence-peer", to), cx);
                                assert_eq!(panel.read(cx).active_selection(), Some(to));
                                window.render_frame(cx);
                                window.click("code-graph-fit", cx);
                                window.render_frame(cx);
                            }
                            window.render_to_image().unwrap()
                        })
                        .unwrap();
                    assert!(image.width() > 800 && image.height() > 450);
                    captured.borrow_mut().push((suffix, image));
                }
                if sequence_sample || debug_sample {
                    handle
                        .update(cx, |_, window, cx| {
                            window.click("code-graph-close", cx);
                            wb.update(cx, |wb, cx| wb.stop_lsp_server(cx));
                        })
                        .unwrap();
                    cx.update(|cx| cx.quit());
                    return;
                }
                eprintln!("120 drag frames P95 {:?}", drag_frames(handle, cx));
                let (start, end, steps) = match expected {
                    4 => ("Reset_Handler", "delay_200ms", 2),
                    100 => ("task_0_9", "output_0", 9),
                    _ => ("main", "DrawText", 3),
                };
                handle
                    .update(cx, |_, window, cx| {
                        let panel = wb.read(cx).code_graph.as_ref().unwrap().panel.read(cx);
                        let [from, to] = [start, end].map(|name| {
                            let id = panel
                                .frame
                                .graph
                                .nodes()
                                .iter()
                                .position(|n| n.item.name == name)
                                .unwrap();
                            SharedString::from(format!("code-graph-node-{id}"))
                        });
                        window.click(from, cx);
                        window.click("code-graph-paths", cx);
                        window.click("code-graph-fit", cx);
                        window.click(to, cx);
                        window.click("code-graph-path-end", cx);
                    })
                    .unwrap();
                until(cx, |cx| {
                    let panel = wb.read(cx).code_graph.as_ref().unwrap().panel.read(cx);
                    !panel.any_busy()
                })
                .await;
                let image = handle
                    .update(cx, |_, window, cx| {
                        window.render_frame(cx);
                        window.render_frame(cx);
                        let panel = wb.read(cx).code_graph.as_ref().unwrap().panel.read(cx);
                        assert_eq!(panel.current_path().len(), steps + 1);
                        let bounds = window.find("code-graph-canvas").bounds();
                        for id in panel.current_path() {
                            let node =
                                window.find(SharedString::from(format!("code-graph-node-{id}")));
                            assert!(bounds.contains(&node.bounds().center()));
                        }
                        let strip = window.find("code-graph-path-steps").bounds();
                        let last = window.find(("code-graph-path-node", steps)).bounds();
                        assert!(strip.contains(&last.center()), "{strip:?} / {last:?}");
                        let image = window.render_to_image().unwrap();
                        window.press("right", cx);
                        window.render_frame(cx);
                        let first = window.find(("code-graph-path-node", 0usize)).bounds();
                        assert!(strip.contains(&first.center()), "{strip:?} / {first:?}");
                        window.click("code-graph-paths", cx);
                        image
                    })
                    .unwrap();
                captured.borrow_mut().push(("paths", image));
                if expected != 100 {
                    let name = if expected == 4 {
                        "main"
                    } else {
                        "Display_Update"
                    };
                    handle
                        .update(cx, |_, window, cx| {
                            window.render_frame(cx);
                            let panel = wb.read(cx).code_graph.as_ref().unwrap().panel.read(cx);
                            let id = panel
                                .frame
                                .graph
                                .nodes()
                                .iter()
                                .position(|n| n.item.name == name)
                                .unwrap();
                            window.click(SharedString::from(format!("code-graph-node-{id}")), cx);
                            window.render_frame(cx);
                            window.click("code-graph-flow", cx);
                        })
                        .unwrap();
                    until(cx, |cx| {
                        !wb.read(cx)
                            .code_graph
                            .as_ref()
                            .unwrap()
                            .panel
                            .read(cx)
                            .any_busy()
                    })
                    .await;
                    for (mode, suffix) in [
                        (ThemeMode::Light, "flow-light"),
                        (ThemeMode::Dark, "flow-dark"),
                    ] {
                        let image = handle
                            .update(cx, |_, window, cx| {
                                Theme::change(mode, None, cx);
                                window.render_frame(cx);
                                window.render_frame(cx);
                                let panel = wb.read(cx).code_graph.as_ref().unwrap().panel.clone();
                                let (id, yes, target) = {
                                    let flow = panel.read(cx).flow.as_ref().unwrap();
                                    assert_eq!(flow.graph.nodes[0].text, name);
                                    let (i, edge) = flow
                                        .graph
                                        .edges
                                        .iter()
                                        .enumerate()
                                        .find(|(_, e)| {
                                            e.branch == pinara_core::code_graph::FlowBranch::True
                                        })
                                        .unwrap();
                                    (edge.from, i, edge.to)
                                };
                                if expected == 4 {
                                    panel.update(cx, |p, cx| p.center_on(id, cx));
                                } else {
                                    window.click(
                                        SharedString::from(format!("code-flow-node-{id}")),
                                        cx,
                                    );
                                }
                                window.render_frame(cx);
                                let image = window.render_to_image().unwrap();
                                window.click(("code-flow-branch", yes), cx);
                                assert_eq!(panel.read(cx).active_selection(), Some(target));
                                window.render_frame(cx);
                                window.click("code-graph-fit", cx);
                                image
                            })
                            .unwrap();
                        captured.borrow_mut().push((suffix, image));
                    }
                    handle
                        .update(cx, |_, window, cx| {
                            window.click("code-graph-flow-back", cx);
                            window.render_frame(cx);
                        })
                        .unwrap();
                }
                if expected == 4 {
                    measure_focus(handle, &wb, cx).await;
                    let image = handle
                        .update(cx, |_, window, cx| {
                            window.render_frame(cx);
                            window.render_to_image().unwrap()
                        })
                        .unwrap();
                    captured.borrow_mut().push(("sites", image));
                }
                handle
                    .update(cx, |_, window, cx| {
                        window.click("code-graph-close", cx);
                        wb.update(cx, |wb, cx| wb.stop_lsp_server(cx));
                    })
                    .unwrap();
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    assert_eq!(
        frames.borrow().len(),
        match expected {
            5 | 10 => 2,
            4 => 6,
            100 => 3,
            _ => 5,
        }
    );
    if let Some(out) = std::env::var_os("PINARA_GRAPH_CAPTURE_DIR") {
        std::fs::create_dir_all(&out).unwrap();
        for (suffix, image) in frames.borrow().iter() {
            image
                .save(Path::new(&out).join(format!("{sample}-{suffix}.png")))
                .unwrap();
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
