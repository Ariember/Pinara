#[cfg(windows)]
mod board;

use super::*;
use crate::app::{
    flash::tests::{click, f103_workbench, open_fixture_panel},
    tests::pump_until,
};
use gpui_kit::TestAppContext;

impl PinaraWorkbench {
    pub(in crate::app) fn test_graph_debug_snapshot(&mut self, root: &Path) -> u64 {
        use crate::app::flash::tests::{build_synthetic_arm_elf, inject_admitted_build_artifact};
        let artifact = inject_admitted_build_artifact(
            self,
            &root.join("firmware.elf"),
            &build_synthetic_arm_elf(&[(0x0800_0000, &[0x11; 64])]),
            "graph-debug",
        );
        let finished = artifact.build_finished_at_ms;
        self.debug_panel.snapshot = Some(Box::new(artifact));
        finished
    }

    pub(in crate::app) fn test_graph_debug_event(
        &mut self,
        event: DebugEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, DebugEvent::Stopped { .. }) {
            let (stop, _) = oneshot::channel();
            self.debug_panel.stop = Some(DebugStopHandle::new(CancelToken::new(), stop));
        }
        if let DebugEvent::Breakpoint(cmd, _) = &event
            && !self
                .debug_panel
                .breakpoints
                .iter()
                .any(|bp| bp.requested == cmd.requested)
        {
            self.toggle_breakpoint(cmd.requested.clone(), cx);
        }
        self.apply_debug_event(event, window, cx);
    }
}

#[gpui_kit::test]
fn inspection_sidebar_resize_and_collapse(cx: &mut TestAppContext) {
    use gpui_kit::{point, px, size, test::TestWindowExt as _};
    use pinara_engine::debug::{FrameContext, StopId, StopOverview};

    cx.background_executor.allow_parking();
    let dir = crate::app::tests::unique_test_dir("inspection-sidebar");
    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        gpui_kit::base::set_reduce_motion_preference(
            gpui_kit::base::ReduceMotionPreference::Reduce,
            cx,
        );
        PinaraWorkbench::new_with_config(
            pinara_engine::EngineRuntime::new().unwrap(),
            None,
            None,
            crate::workbench::WorkbenchConfig {
                config_dir: Some(dir.join("config")),
                auto_probe_tools_on_startup: false,
                ..Default::default()
            },
            window,
            cx,
        )
    });
    vcx.simulate_resize(size(px(1440.), px(1024.)));
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.open_results_tab(ResultsTab::Debug, cx);
            let state = &mut w.debug_panel.inspection;
            state.frame = Some(FrameContext {
                stop: StopId {
                    session: TaskId(1),
                    generation: 1,
                },
                level: 0,
            });
            state.overview = Some(StopOverview {
                thread_id: Some("1".into()),
                frames: Ok(vec![]),
                registers: Ok(vec![
                    ("r0".into(), "0x4".into()),
                    ("r1".into(), "0x0".into()),
                    ("r2".into(), "0x8".into()),
                    ("r3".into(), "0x10".into()),
                    ("r4".into(), "0x20".into()),
                    ("sp".into(), "0x20004fc0".into()),
                    ("pc".into(), "0x80000ee".into()),
                ]),
            });
        });
        // MotionReveal measures the groups on the first frame, then applies their heights.
        window.render_frame(cx);
        window.render_frame(cx);
        let initial = window.find("debug-inspection").bounds();
        let r0 = window.find("debug-register-r0").bounds();
        let pc = window.find("debug-register-pc").bounds();
        assert!(window.find("debug-register-sp").bounds().top() < pc.top());
        assert!(pc.top() < r0.top());
        assert_eq!(window.find("debug-register-r1").bounds().top(), r0.top());
        assert!(window.find("debug-register-r2").bounds().top() > r0.top());
        #[cfg(windows)]
        let caption = {
            let controls = window.find("window-controls").bounds();
            assert_eq!(controls.right(), initial.right());
            assert_eq!(controls.top(), initial.top());
            assert!(window.find("debug-inspection-collapse").bounds().right() <= controls.left());
            controls
        };
        assert!(
            window.find("debug-watch-add").visible(),
            "{initial:?}, {:?}",
            window.find("debug-watch-add").bounds()
        );
        let start = window.find("inspection-resize-handle").bounds().center();
        window.drag(start, start - point(px(300.), px(0.)), cx);
        window.render_frame(cx);
        let wide = window.find("debug-inspection").bounds();
        assert_eq!(
            window.find("debug-tab-watch").bounds().top(),
            window.find("debug-tab-live-rtt").bounds().top()
        );
        assert!(
            window.find("debug-tab-live-rtt").bounds().right()
                <= window.find("debug-inspection-collapse").bounds().left()
        );
        assert!(
            wide.size.width > initial.size.width + px(280.),
            "{initial:?} -> {wide:?}"
        );
        let sp = window.find("debug-register-sp").bounds();
        let pc = window.find("debug-register-pc").bounds();
        assert_eq!(sp.top(), pc.top());
        assert!(sp.right() <= pc.left());
        let r0 = window.find("debug-register-r0").bounds();
        let r3 = window.find("debug-register-r3").bounds();
        let r4 = window.find("debug-register-r4").bounds();
        assert_eq!(r0.top(), r3.top());
        assert!(r3.right() <= wide.right());
        assert!(r4.top() > r0.top());
        assert_eq!(r4.left(), r0.left());
        window.click("debug-group-watch", cx);
        window.render_frame(cx);
        assert!(window.find_all("debug-watch-add").is_empty());
        window.click("debug-inspection-collapse", cx);
        window.render_frame(cx);
        assert!(window.find_all("debug-inspection").is_empty());
        #[cfg(windows)]
        {
            assert_eq!(window.find("window-controls").bounds(), caption);
            assert!(window.find("btn-toolbar-more").bounds().right() <= caption.left());
        }
        window.click("debug-inspection-expand", cx);
        window.render_frame(cx);
        assert_eq!(window.find("debug-inspection").bounds(), wide);
        let start = window.find("inspection-resize-handle").bounds().center();
        window.drag(start, start + point(px(470.), px(0.)), cx);
        window.render_frame(cx);
        assert_eq!(
            window.find("debug-inspection").bounds().size.width,
            px(crate::app::MIN_INSPECTION_WIDTH)
        );
        assert!(
            window.find("debug-register-r1").bounds().top()
                > window.find("debug-register-r0").bounds().top()
        );
        #[cfg(windows)]
        {
            assert_eq!(window.find("window-controls").bounds(), caption);
            assert!(window.find_all("debug-tab-watch").is_empty());
            window.click("debug-inspection-menu", cx);
            window.render_frame(cx);
            window.within("popup-menu").click(1usize, cx);
            window.render_frame(cx);
            assert_eq!(
                wb.read(cx).debug_panel.inspection.section,
                inspection::InspectionSection::Memory
            );
        }
        window.double_click("inspection-resize-handle", cx);
        window.render_frame(cx);
        assert_eq!(window.find("debug-inspection").bounds(), initial);
    });

    // Leaving Debug closes the same sidebar as the collapse button.
    let open_width = vcx.update(|window, cx| {
        cx.set_reduce_motion(false);
        let width = window.find("workbench-inspection-slot").bounds().size.width;
        wb.update(cx, |w, cx| w.open_results_tab(ResultsTab::Output, cx));
        window.render_frame(cx);
        width
    });
    vcx.executor()
        .advance_clock(std::time::Duration::from_millis(64));
    vcx.update(|window, cx| {
        window.render_frame(cx);
        let width = window.find("workbench-inspection-slot").bounds().size.width;
        assert!(width > px(0.) && width < open_width);
        assert!(window.try_find("inspection-resize-handle").is_none());
        cx.set_reduce_motion(true);
        window.render_frame(cx);
        assert!(window.try_find("debug-inspection").is_none());
        wb.update(cx, |w, cx| w.open_results_tab(ResultsTab::Debug, cx));
        window.render_frame(cx);
        assert_eq!(
            window.find("workbench-inspection-slot").bounds().size.width,
            open_width
        );
    });
    #[cfg(windows)]
    {
        vcx.simulate_resize(size(px(820.), px(640.)));
        vcx.update(|window, cx| {
            for collapsed in [false, true] {
                wb.update(cx, |w, cx| {
                    w.debug_panel.inspection_collapsed = collapsed;
                    cx.notify();
                });
                window.render_frame(cx);
                let mut right = window.viewport_size().width - px(6.);
                for id in ["close", "maximize", "minimize"] {
                    let button = window.within("window-controls").find(id);
                    assert!(button.visible());
                    assert_eq!(button.bounds().right(), right);
                    right = button.bounds().left();
                }
                let serial = window.find("btn-toolbar-serial").bounds();
                for id in [
                    "btn-toolbar-build",
                    "btn-toolbar-flash-run",
                    "btn-toolbar-debug-run",
                ] {
                    assert_eq!(window.find(id).bounds().size, serial.size);
                }
                assert!(window.find("btn-toolbar-more").bounds().right() <= right);
            }
        });
    }
}

#[test]
fn svd_target_switch_discards_pending_catalog_and_prevents_automatic_replay() {
    let mut svd = inspection::SvdInspectionUi::default();
    svd.bind_target("STM32F103C8Tx".into(), None);
    let pending = pinara_engine::process::CancelToken::new();
    svd.discover_cancel = Some(pending.clone());
    svd.loading = true;
    svd.expanded_peripherals.insert("USART1".into());
    let seq = svd.load_seq;
    svd.bind_target("STM32F407VGTx".into(), None);
    assert!(pending.is_cancelled());
    assert_ne!(seq, svd.load_seq);
    assert!(!svd.loading);
    assert!(svd.expanded_peripherals.is_empty());

    let path = PathBuf::from("chosen.svd");
    svd.user_override_path = Some(path.clone());
    svd.expanded_peripherals.insert("RCC".into());
    svd.bind_target("STM32F103C8Tx".into(), None);
    assert_eq!(svd.user_override_path, Some(path));
    assert!(svd.expanded_peripherals.is_empty());
}

#[gpui_kit::test]
fn d04_discards_late_inspection_replies(cx: &mut TestAppContext) {
    use pinara_engine::debug::{FrameContext, StopId, StopOverview};
    let dir = crate::app::tests::unique_test_dir("d04-offline");
    cx.background_executor.allow_parking();
    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        PinaraWorkbench::new_with_config(
            pinara_engine::EngineRuntime::new().unwrap(),
            None,
            None,
            crate::workbench::WorkbenchConfig {
                config_dir: Some(dir.join("config")),
                auto_probe_tools_on_startup: false,
                ..Default::default()
            },
            window,
            cx,
        )
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            let (stop, _rx) = oneshot::channel();
            w.debug_panel.stop = Some(DebugStopHandle::new(CancelToken::new(), stop));
            let frame = FrameContext {
                stop: StopId {
                    session: TaskId(1),
                    generation: 1,
                },
                level: 0,
            };
            let mut apply = |w: &mut PinaraWorkbench, event| w.apply_debug_event(event, window, cx);
            for generation in [1, 3] {
                apply(w, DebugEvent::State(DebugState::Halted));
                apply(
                    w,
                    DebugEvent::Stopped {
                        stop: StopId {
                            session: TaskId(1),
                            generation,
                        },
                        reason: String::new(),
                        source: None,
                    },
                );
            }
            apply(
                w,
                DebugEvent::Overview(
                    frame.stop,
                    StopOverview {
                        thread_id: Some("1".into()),
                        frames: Ok(vec![]),
                        registers: Ok(vec![]),
                    },
                ),
            );
            apply(w, DebugEvent::Locals(frame, Ok(vec![])));
            let current = w.debug_panel.inspection.frame.unwrap();
            assert_eq!(current.stop.generation, 3);
            let previous_session = FrameContext {
                stop: StopId {
                    session: TaskId(0),
                    ..current.stop
                },
                ..current
            };
            apply(w, DebugEvent::Locals(previous_session, Ok(vec![])));
            assert!(
                w.debug_panel.inspection.locals.is_none()
                    && w.debug_panel.inspection.overview.is_none()
            );
            w.debug_panel.inspection.expression = "step".into();
            apply(
                w,
                DebugEvent::Evaluated(
                    FrameContext {
                        level: 1,
                        ..current
                    },
                    "step".into(),
                    Ok("17".into()),
                ),
            );
            apply(
                w,
                DebugEvent::Evaluated(current, "base".into(), Ok("99".into())),
            );
            assert!(w.debug_panel.inspection.value.is_none());
            apply(
                w,
                DebugEvent::Evaluated(current, "step".into(), Ok("3".into())),
            );
            assert_eq!(w.debug_panel.inspection.value, Some(Ok("3".into())));
            apply(w, DebugEvent::State(DebugState::Disconnected));
            apply(w, DebugEvent::State(DebugState::Stopping));
            apply(w, DebugEvent::State(DebugState::Idle));
            assert_eq!(w.debug_panel.state, Some(DebugState::Disconnected));
            assert_eq!(w.debug_panel.status, DebugState::Disconnected.label());
            apply(
                w,
                DebugEvent::Evaluated(current, "step".into(), Ok("3".into())),
            );
            assert!(
                w.debug_panel.inspection.frame.is_none()
                    && w.debug_panel.inspection.value.is_none()
            );
        })
    });
}

#[gpui_kit::test]
fn f9_toggles_source_intent_without_a_session(cx: &mut TestAppContext) {
    use crate::{
        app::{bind_shortcuts, tests::unique_test_dir},
        workbench::WorkbenchConfig,
    };
    use gpui_kit::test::TestWindowExt as _;
    let dir = unique_test_dir("d03-offline");
    let file = dir.join("main.c");
    std::fs::write(&file, "int main(void) { return 0; }\n").unwrap();
    cx.background_executor.allow_parking();
    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        gpui_kit::base::set_reduce_motion_preference(
            gpui_kit::base::ReduceMotionPreference::Reduce,
            cx,
        );
        bind_shortcuts(cx);
        PinaraWorkbench::new_with_config(
            pinara_engine::EngineRuntime::new().unwrap(),
            Some(dir.clone()),
            Some(file.clone()),
            WorkbenchConfig {
                config_dir: Some(dir.join("config")),
                auto_probe_tools_on_startup: false,
                ..Default::default()
            },
            window,
            cx,
        )
    });
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            w.active_tab().is_some() && w.is_workspace_trust_modal_open()
        })
    });
    vcx.update(|window, cx| window.render_frame(cx));
    // An editor shortcut must not reach the document behind the trust prompt.
    vcx.simulate_keystrokes("f9");
    wb.read_with(vcx, |w, _| assert!(w.debug_panel.breakpoints.is_empty()));
    vcx.simulate_keystrokes("escape");
    vcx.update(|window, cx| window.render_frame(cx));
    wb.read_with(vcx, |w, _| {
        assert!(!w.is_workspace_trust_modal_open());
        assert!(!w.workspace_trust_state().is_trusted());
    });
    for present in [true, false, true] {
        vcx.simulate_keystrokes("f9");
        vcx.run_until_parked();
        wb.read_with(vcx, |w, _| {
            assert_eq!(w.debug_panel.breakpoints.len(), usize::from(present));
            if let Some(bp) = w.debug_panel.breakpoints.first() {
                assert_eq!(
                    FilePathKey::from_path(&bp.requested.path),
                    FilePathKey::from_path(&file)
                );
                assert_eq!(bp.requested.line, 1);
                assert!(bp.enabled && bp.bound.is_none());
            }
        });
    }
    let gutter = vcx.update(|window, cx| {
        use gpui_kit::base::input::{GutterColumn, InputHitArea};
        use gpui_kit::{point, px};
        window.render_frame(cx);
        let w = wb.read(cx);
        let editor = w.active_tab().unwrap().editor.entity().read(cx);
        let y = editor.row_bounds(1).unwrap().center().y;
        let left = editor.input_bounds().left();
        (0..120)
            .map(|offset| point(left + px(offset as f32), y))
            .find(|&point| {
                editor.hit_test(point).is_some_and(|hit| {
                    hit.row == Some(1)
                        && matches!(
                            hit.area,
                            InputHitArea::Gutter {
                                column: Some(GutterColumn::Icons),
                                ..
                            }
                        )
                })
            })
            .expect("breakpoint gutter on second row")
    });
    vcx.simulate_click(gutter, Default::default());
    vcx.run_until_parked();
    assert_eq!(
        wb.read_with(vcx, |w, _| w
            .debug_panel
            .breakpoints
            .iter()
            .map(|b| b.requested.line)
            .collect::<Vec<_>>()),
        [1, 2]
    );
    vcx.update(|_, cx| {
        wb.update(cx, |w, cx| w.open_results_tab(ResultsTab::Debug, cx));
    });
    for (width, selector, line) in [
        (720., "debug-bp-source-0", 1),
        (1440., "debug-bp-source-1", 2),
    ] {
        vcx.simulate_resize(gpui_kit::size(px(width), px(900.)));
        click(vcx, selector);
        wb.read_with(vcx, |w, cx| {
            assert_eq!(
                w.active_tab().unwrap().editor.cursor_position(cx).line + 1,
                line
            );
            assert_eq!(w.debug_panel.breakpoints.len(), 2);
        });
    }
    click(vcx, "debug-bp-enable-0");
    wb.read_with(vcx, |w, _| {
        let bp = &w.debug_panel.breakpoints[0];
        assert!(!bp.enabled);
        assert_eq!(w.debug_source_path(&bp.requested.path), Path::new("main.c"));
    });
    click(vcx, "debug-bp-enable-0");
    wb.read_with(vcx, |w, _| assert!(w.debug_panel.breakpoints[0].enabled));
    click(vcx, "debug-bp-remove-0");
    wb.read_with(vcx, |w, _| {
        assert_eq!(w.debug_panel.breakpoints.len(), 1);
        assert_eq!(w.debug_panel.breakpoints[0].requested.line, 2);
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.open_folder(dir.join("config"), window, cx);
            assert!(w.debug_panel.breakpoints.is_empty());
        })
    });
}

#[gpui_kit::test]
#[ignore = "downloads the F103 fixture and exercises source breakpoints and stepping on ST-LINK"]
fn d03_workbench_source_controls(cx: &mut TestAppContext) {
    let (wb, vcx) = f103_workbench("d03", cx);
    let artifact = wb.read_with(vcx, |w, _| w.flash_inputs().unwrap().0.clone());
    eprintln!(
        "artifact {} · {}",
        artifact.artifact_id, artifact.elf_sha256
    );
    let path = artifact.workspace_root.join("main.c");
    vcx.update(|window, cx| wb.update(cx, |w, cx| w.open_path(path.clone(), window, cx)));
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| w.tab_strip.find_by_path(&path).is_some())
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.active_tab().unwrap().editor.jump_to_line_column(
                26,
                None,
                ColumnUnit::Display,
                window,
                cx,
            );
        })
    });
    open_fixture_panel(&wb, vcx, "btn-toolbar-debug");
    click(vcx, "debug-toggle-breakpoint");
    assert!(
        wb.read_with(vcx, |w, _| w.debug_panel.breakpoints.len() == 1
            && w.debug_panel.breakpoints[0].requested.line == 26)
    );
    let wait_line = |vcx: &mut gpui_kit::VisualTestContext, lines: &[u32]| {
        pump_until(vcx, 1400, |cx| {
            wb.read_with(cx, |w, app| {
                let p = &w.debug_panel;
                assert!(
                    p.task.is_some() && p.error.is_empty(),
                    "{} {}",
                    p.status,
                    p.error
                );
                assert!(
                    p.breakpoints.iter().all(|b| b.error.is_none()),
                    "{:?}",
                    p.breakpoints.iter().find_map(|b| b.error.as_ref())
                );
                !p.pending
                    && p.stopped.as_ref().is_some_and(|loc| {
                        FilePathKey::from_path(&loc.path) == FilePathKey::from_path(&path)
                            && lines.contains(&loc.line)
                            && w.active_tab().map(|t| {
                                (
                                    t.meta.path_key.clone(),
                                    t.editor.cursor_position(app).line + 1,
                                )
                            }) == Some((FilePathKey::from_path(&path), loc.line))
                    })
            })
        });
        wb.read_with(vcx, |w, _| {
            eprintln!("{} · {:?}", w.debug_panel.reason, w.debug_panel.stopped)
        });
    };
    click(vcx, "debug-launch");
    wait_line(vcx, &[23]);
    wb.read_with(vcx, |w, _| {
        let bound = w.debug_panel.breakpoints[0].bound.as_ref().unwrap();
        assert_eq!(bound.actual.line, 26);
        assert_eq!(
            FilePathKey::from_path(&bound.actual.path),
            FilePathKey::from_path(&path)
        );
    });
    click(vcx, "debug-continue");
    wait_line(vcx, &[26]);
    assert!(wb.read_with(vcx, |w, _| w.debug_panel.reason == "breakpoint-hit"));
    click(vcx, "debug-step");
    wait_line(vcx, &[18]);
    click(vcx, "debug-next");
    wait_line(vcx, &[19]);
    click(vcx, "debug-finish");
    wait_line(vcx, &[26, 27]);
    let wait_bound = |vcx: &mut gpui_kit::VisualTestContext, enabled: bool| {
        pump_until(vcx, 600, |cx| {
            wb.read_with(cx, |w, _| {
                let bp = &w.debug_panel.breakpoints[0];
                assert!(bp.error.is_none(), "{:?}", bp.error);
                !w.debug_panel.pending && bp.enabled == enabled && bp.bound.is_some() == enabled
            })
        });
    };
    click(vcx, "debug-bp-enable-0");
    wait_bound(vcx, false);
    let wait_running = |vcx: &mut gpui_kit::VisualTestContext| {
        pump_until(vcx, 600, |cx| {
            wb.read_with(cx, |w, _| {
                assert!(w.debug_panel.error.is_empty(), "{}", w.debug_panel.error);
                !w.debug_panel.pending
                    && w.debug_panel.state == Some(DebugState::Running)
                    && w.debug_panel.stopped.is_none()
            })
        })
    };
    click(vcx, "debug-continue");
    wait_running(vcx);
    click(vcx, "debug-interrupt");
    wait_line(vcx, &(10..=28).collect::<Vec<_>>());
    assert_ne!(
        wb.read_with(vcx, |w, _| w.debug_panel.reason.clone()),
        "breakpoint-hit"
    );
    click(vcx, "debug-bp-enable-0");
    wait_bound(vcx, true);
    click(vcx, "debug-continue");
    wait_line(vcx, &[26]);
    click(vcx, "debug-bp-remove-0");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| w.debug_panel.breakpoints.is_empty())
    });
    click(vcx, "debug-continue");
    wait_running(vcx);
    click(vcx, "debug-stop-resume");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.debug_panel.task.is_none())
    });
    wb.read_with(vcx, |w, _| {
        assert_eq!(
            w.debug_panel.status,
            tr!("devices.debug.status_resumed_disconnected")
        );
        assert!(w.runtime.device_locks().active_leases().is_empty());
    });
}

#[gpui_kit::test]
#[ignore = "downloads the F103 fixture, then attaches through the workbench"]
fn d02_workbench_launch_attach_and_stop(cx: &mut TestAppContext) {
    let (wb, vcx) = f103_workbench("d02", cx);
    open_fixture_panel(&wb, vcx, "btn-toolbar-debug");
    assert_eq!(
        wb.read_with(vcx, |w, _| w.results_tab),
        Some(ResultsTab::Debug)
    );
    let halted = |cx: &mut gpui_kit::VisualTestContext| {
        wb.read_with(cx, |w, _| {
            assert!(w.debug_panel.task.is_some(), "{}", w.debug_panel.status);
            w.debug_panel.status == DebugState::Halted.label()
        })
    };
    click(vcx, "debug-launch");
    pump_until(vcx, 1200, halted);
    assert!(wb.read_with(vcx, |w, _| {
        w.debug_panel.verification == Verification::Passed
    }));
    click(vcx, "debug-stop-halt");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.debug_panel.task.is_none())
    });
    assert_eq!(
        wb.read_with(vcx, |w, _| w.debug_panel.status.clone()),
        tr!("devices.debug.status_halted_disconnected")
    );
    click(vcx, "debug-attach");
    pump_until(vcx, 1200, halted);
    assert!(wb.read_with(vcx, |w, _| {
        w.debug_panel.verification == Verification::Unknown
    }));
    click(vcx, "debug-stop-resume");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.debug_panel.task.is_none())
    });
    assert_eq!(
        wb.read_with(vcx, |w, _| w.debug_panel.status.clone()),
        tr!("devices.debug.status_resumed_disconnected")
    );
    click(vcx, "debug-attach");
    pump_until(vcx, 1200, halted);
    let locks = wb.read_with(vcx, |w, _| w.runtime.device_locks());
    assert!(!vcx.simulate_close(), "window must wait for detach");
    pump_until(vcx, 1200, |_| locks.active_leases().is_empty());
}

#[gpui_kit::test]
#[ignore = "attaches to a running STM32F103 minimal C fixture via ST-LINK, then resumes it"]
fn d04_workbench_inspects_frames(cx: &mut TestAppContext) {
    let (wb, vcx) = f103_workbench("d04", cx);
    let artifact = wb.read_with(vcx, |w, _| w.flash_inputs().unwrap().0.clone());
    eprintln!("{} · {}", artifact.artifact_id, artifact.elf_sha256);
    open_fixture_panel(&wb, vcx, "btn-toolbar-debug");
    vcx.update(|_, cx| {
        wb.update(cx, |w, cx| {
            w.toggle_breakpoint(
                SourceLine {
                    path: artifact.workspace_root.join("main.c"),
                    line: 19,
                },
                cx,
            )
        })
    });
    click(vcx, "debug-attach");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            assert!(w.debug_panel.task.is_some(), "{}", w.debug_panel.status);
            w.debug_panel.inspection.locals.is_some()
        })
    });
    click(vcx, "debug-continue");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            let p = &w.debug_panel;
            p.stopped.as_ref().is_some_and(|s| s.line == 19)
                && !p.pending
                && p.inspection.locals.is_some()
        })
    });
    let next = wb.read_with(vcx, |w, _| {
        let s = &w.debug_panel.inspection;
        let overview = s.overview.as_ref().unwrap();
        let frames = overview.frames.as_ref().unwrap();
        let regs = overview.registers.as_ref().unwrap();
        let vars = s.locals.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(frames[0].function.as_deref(), Some("pinara_accumulate"));
        assert_eq!(frames[1].function.as_deref(), Some("main"));
        assert_eq!(frames[1].source.as_ref().unwrap().line, 26);
        let reg = |key| {
            u32::from_str_radix(
                regs.iter()
                    .find(|(n, _)| n == key)
                    .unwrap()
                    .1
                    .trim_start_matches("0x"),
                16,
            )
            .unwrap()
        };
        let var = |key| {
            vars.iter()
                .find(|v| v.name == key)
                .unwrap()
                .value
                .as_ref()
                .unwrap()
                .parse::<u32>()
                .unwrap()
        };
        assert_eq!(
            reg("pc"),
            u32::from_str_radix(
                frames[0]
                    .address
                    .as_deref()
                    .unwrap()
                    .trim_start_matches("0x"),
                16
            )
            .unwrap()
        );
        assert!((0x20000000..=0x20005000).contains(&reg("sp")));
        assert_eq!(var("step"), 3);
        assert_eq!(var("next_val"), var("base").wrapping_add(3));
        eprintln!(
            "frames={frames:?} · pc={:#x} sp={:#x} · locals={vars:?}",
            reg("pc"),
            reg("sp")
        );
        var("next_val").to_string()
    });
    assert_eq!(
        submit_expression(&wb, vcx, "g_boot_magic").unwrap(),
        "1346981441"
    );
    assert!(submit_expression(&wb, vcx, "g_tick_count++").is_err());
    assert_eq!(submit_expression(&wb, vcx, "base + step").unwrap(), next);
    click(vcx, "debug-frame-1");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| w.debug_panel.inspection.value.is_some())
    });
    wb.read_with(vcx, |w, cx| {
        let s = &w.debug_panel.inspection;
        assert_eq!(s.frame.unwrap().level, 1);
        assert!(
            s.value
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap_err()
                .contains("base")
        );
        let vars = s.locals.as_ref().unwrap().as_ref().unwrap();
        assert!(vars.iter().all(|v| v.name != "next_val"));
        assert!(
            vars.iter()
                .any(|v| v.name == "step" && v.value.as_deref() == Some("3") && !v.argument)
        );
        assert_eq!(
            w.active_tab().unwrap().editor.cursor_position(cx).line + 1,
            26
        );
        assert_eq!(w.debug_panel.stopped.as_ref().unwrap().line, 19);
    });
    click(vcx, "debug-frame-0");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            w.debug_panel.inspection.value == Some(Ok(next.clone()))
        })
    });
    click(vcx, "debug-frame-1");
    click(vcx, "debug-finish");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            let p = &w.debug_panel;
            assert!(p.error.is_empty(), "{}", p.error);
            p.reason == "function-finished"
                && !p.pending
                && p.inspection.frame.is_some_and(|f| f.level == 0)
                && p.inspection.locals.is_some()
        })
    });
    click(vcx, "debug-bp-remove-0");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| w.debug_panel.breakpoints.is_empty())
    });
    click(vcx, "debug-continue");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| w.debug_panel.state == Some(DebugState::Running))
    });
    wb.read_with(vcx, |w, _| {
        let s = &w.debug_panel.inspection;
        assert!(
            s.frame.is_none() && s.locals.is_none() && s.value.is_none() && s.overview.is_none()
        );
    });
    click(vcx, "debug-stop-resume");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.debug_panel.task.is_none())
    });
    wb.read_with(vcx, |w, _| {
        assert_eq!(
            w.debug_panel.status,
            tr!("devices.debug.status_resumed_disconnected")
        );
        assert!(w.runtime.device_locks().active_leases().is_empty());
    });
}

fn submit_expression(
    wb: &gpui_kit::Entity<PinaraWorkbench>,
    vcx: &mut gpui_kit::VisualTestContext,
    expr: &str,
) -> Result<String, String> {
    use gpui_kit::Focusable as _;
    vcx.update(|window, cx| {
        let input = wb.read(cx).debug_panel.inspection.input.clone().unwrap();
        input.update(cx, |i, cx| i.set_value(expr.to_owned(), window, cx));
        window.focus(&input.focus_handle(cx), cx);
    });
    vcx.simulate_keystrokes("enter");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            w.debug_panel.inspection.expression == expr && w.debug_panel.inspection.value.is_some()
        })
    });
    wb.read_with(vcx, |w, _| w.debug_panel.inspection.value.clone().unwrap())
}

#[cfg(windows)]
#[gpui_kit::test]
#[ignore = "attaches to a running F103 fixture, rebuilds a temporary copy and terminates its own GDB"]
fn d05_workbench_rebuild_disconnect_and_reattach(cx: &mut TestAppContext) {
    let (wb, vcx) = f103_workbench("d05", cx);
    let original = wb.read_with(vcx, |w, _| w.flash_inputs().unwrap().0.clone());
    let file = original.workspace_root.join("main.c");
    wb.read_with(vcx, |w, _| {
        assert!(w.changed_debug_source(&original).is_none())
    });
    let startup = original.workspace_root.join("startup_stm32f103.c");
    let src = std::fs::read_to_string(&startup).unwrap();
    std::fs::write(&startup, format!("{src}\n/* D05 */\n")).unwrap();
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            w.changed_debug_source(&original) == Some(startup.as_path())
        })
    });
    let ready = |cx: &mut gpui_kit::VisualTestContext| {
        wb.read_with(cx, |w, _| {
            assert!(w.debug_panel.task.is_some(), "{}", w.debug_panel.status);
            w.debug_panel.inspection.locals.is_some()
        })
    };
    open_fixture_panel(&wb, vcx, "btn-toolbar-debug");
    click(vcx, "debug-attach");
    pump_until(vcx, 1200, ready);
    vcx.update(|window, cx| wb.update(cx, |w, cx| w.open_path(file.clone(), window, cx)));
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            w.active_tab()
                .is_some_and(|t| t.meta.path_key == FilePathKey::from_path(&file))
        })
    });
    vcx.update(|window, cx| {
        use gpui_kit::EntityInputHandler as _;
        let editor = wb.read(cx).editor_adapter().entity().clone();
        editor.update(cx, |state, cx| {
            let src = state.text().to_string();
            state.replace_text_in_range(
                Some(0..src.encode_utf16().count()),
                &src.replace("g_boot_magic", "g_d05_magic"),
                window,
                cx,
            );
        });
    });
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            w.active_tab().unwrap().meta.is_dirty()
                && w.changed_debug_source(&original) == Some(file.as_path())
        })
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.trigger_build(pinara_core::BuildActionKind::Build, window, cx);
        })
    });
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| {
            !w.is_building()
                && w.last_build_run()
                    .is_some_and(|r| r.artifact.as_ref() != Some(&original))
        })
    });
    let rebuilt = wb.read_with(vcx, |w, _| {
        let built = w.rebuilt_debug_artifact().expect("new successful build");
        assert_ne!(original.elf_sha256, built.elf_sha256);
        assert_eq!(w.debug_panel.snapshot.as_deref(), Some(&original));
        assert_eq!(w.changed_debug_source(&original), Some(file.as_path()));
        assert!(w.changed_debug_source(built).is_none());
        eprintln!(
            "{} {} -> {} {}",
            original.artifact_id, original.elf_sha256, built.artifact_id, built.elf_sha256
        );
        built.clone()
    });
    open_fixture_panel(&wb, vcx, "btn-toolbar-debug");
    assert_eq!(
        submit_expression(&wb, vcx, "g_boot_magic").unwrap(),
        "1346981441"
    );
    assert!(submit_expression(&wb, vcx, "g_d05_magic").is_err());

    let kill_gdb = format!(
        r#"$p = @(Get-CimInstance Win32_Process -Filter "ParentProcessId = {} AND Name = 'arm-none-eabi-gdb.exe'"); if ($p.Count -ne 1) {{ exit 1 }}; Stop-Process -Id $p[0].ProcessId -ErrorAction Stop"#,
        std::process::id()
    );
    assert!(
        std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", &kill_gdb])
            .status()
            .unwrap()
            .success()
    );
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.debug_panel.task.is_none())
    });
    wb.read_with(vcx, |w, _| {
        let p = &w.debug_panel;
        assert_eq!(p.state, Some(DebugState::Disconnected), "{}", p.status);
        assert!(
            p.stopped.is_none()
                && p.inspection.overview.is_none()
                && p.inspection.locals.is_none()
                && p.inspection.value.is_none()
        );
        assert!(w.runtime.device_locks().active_leases().is_empty());
        eprintln!("{}", p.status);
    });
    click(vcx, "debug-attach");
    pump_until(vcx, 1200, ready);
    assert_eq!(
        wb.read_with(vcx, |w, _| w
            .debug_panel
            .snapshot
            .as_deref()
            .unwrap()
            .artifact_id
            .clone()),
        rebuilt.artifact_id
    );
    assert_eq!(
        submit_expression(&wb, vcx, "g_d05_magic").unwrap(),
        "1346981441"
    );
    assert!(submit_expression(&wb, vcx, "g_boot_magic").is_err());
    click(vcx, "debug-stop-resume");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.debug_panel.task.is_none())
    });
    wb.read_with(vcx, |w, _| {
        assert_eq!(
            w.debug_panel.status,
            tr!("devices.debug.status_resumed_disconnected")
        )
    });
}

#[gpui_kit::test]
fn d2_03_04_05_workbench_watch_memory_svd_fault_and_running_freeze(cx: &mut TestAppContext) {
    use gpui_kit::test::TestWindowExt as _;
    use pinara_core::{
        CortexExceptionKind, ExceptionStackKind, FaultAnalysisReport, FaultCauseId,
        FaultPcPrecision, LanguagePreference, StackedExceptionFrame,
    };
    use pinara_engine::debug::{
        FaultInspectionSnapshot, FaultSourceResolution, FrameContext, LiveWatchSample,
        MemoryPageData, MemorySegment, RttStatus, StackFrame, StopId, StopOverview,
        WatchEntrySnapshot,
    };

    let dir = crate::app::tests::unique_test_dir("d2-inspect-ui");
    let ws_dir = dir.join("project");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let main_c = ws_dir.join("main.c");
    std::fs::write(
        &main_c,
        "int a = 1;\nint b = 0;\nint fault_here(void) {\n    return a / b;\n}\n",
    )
    .unwrap();
    let svd_path = dir.join("STM32F103_test.svd");
    std::fs::write(
        &svd_path,
        r#"<device>
  <name>STM32F103xx</name>
  <size>32</size>
  <access>read-write</access>
  <peripherals>
    <peripheral>
      <name>USART1</name>
      <baseAddress>0x40013800</baseAddress>
      <registers>
        <register><name>SR</name><addressOffset>0x00</addressOffset></register>
        <register><name>DR</name><addressOffset>0x04</addressOffset><readAction>clear</readAction></register>
      </registers>
    </peripheral>
  </peripherals>
</device>"#,
    )
    .unwrap();

    cx.background_executor.allow_parking();
    let config_dir = dir.join("config");
    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        gpui_kit::base::set_reduce_motion_preference(
            gpui_kit::base::ReduceMotionPreference::Reduce,
            cx,
        );
        PinaraWorkbench::new_with_config(
            pinara_engine::EngineRuntime::new().unwrap(),
            Some(ws_dir.clone()),
            None,
            crate::workbench::WorkbenchConfig {
                config_dir: Some(config_dir.clone()),
                auto_probe_tools_on_startup: false,
                ..Default::default()
            },
            window,
            cx,
        )
    });

    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| w.workspace.is_some())
    });

    // Open Debug tab, test T2 CMSIS-Pack SVD docking + local override precedence, add Watch & Live Watch
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.open_results_tab(ResultsTab::Debug, cx);
            w.add_watch_expression("g_tick_count".into(), cx);
            w.add_live_watch_expression("g_tick_count".into(), cx);
            w.set_target_svd_asset(
                Some(pinara_core::SvdAssetRef {
                    path: svd_path.clone(),
                    origin: pinara_core::SvdSourceOrigin::CmsisPack,
                    device_name: Some("STM32F103xx".into()),
                    pack_id: Some("Keil.STM32F1xx_DFP.2.4.1".into()),
                }),
                window,
                cx,
            );
        });
        window.render_frame(cx);
    });

    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            w.debug_panel
                .inspection
                .svd
                .loaded_asset
                .as_ref()
                .is_some_and(|a| a.origin == pinara_core::SvdSourceOrigin::CmsisPack)
        })
    });

    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.select_local_svd_path(svd_path.clone(), true, window, cx);
        });
        window.render_frame(cx);
    });

    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            w.debug_panel
                .inspection
                .svd
                .loaded_asset
                .as_ref()
                .is_some_and(|a| a.origin == pinara_core::SvdSourceOrigin::LocalSelection)
        })
    });

    // Verify local persistence wrote under config_dir/debug_inspection and never polluted workspace repo
    pump_until(vcx, 600, |_| {
        config_dir
            .join("debug_inspection")
            .read_dir()
            .is_ok_and(|mut rd| {
                rd.any(|e| e.is_ok_and(|f| f.path().extension().is_some_and(|x| x == "json")))
            })
    });
    assert!(!ws_dir.join(".pinara").exists());

    // Switch to SVD tab and expand USART1 before stop
    click(vcx, "debug-tab-svd");
    click(vcx, "debug-svd-periph-USART1");

    // Wire mock session channels and deliver Stop #1
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    let stop1 = StopId {
        session: TaskId(77),
        generation: 1,
    };
    let frame1 = FrameContext {
        stop: stop1,
        level: 0,
    };
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            let (stop_sender, _stop_receiver) = oneshot::channel();
            w.debug_panel.stop = Some(DebugStopHandle::new(CancelToken::new(), stop_sender));
            w.debug_panel.task = Some(Task::ready(()));
            w.debug_panel.commands = Some(cmd_tx.clone());
            w.apply_debug_event(DebugEvent::State(DebugState::Halted), window, cx);
            w.apply_debug_event(
                DebugEvent::Stopped {
                    stop: stop1,
                    reason: "breakpoint-hit".into(),
                    source: None,
                },
                window,
                cx,
            );
        });
        window.render_frame(cx);
    });

    // Drain emitted commands on Stop #1: Watch batch + ONLY safe SVD register `SR` (never `DR`!)
    let mut emitted = Vec::new();
    while let Ok(cmd) = cmd_rx.try_recv() {
        emitted.push(cmd);
    }
    assert!(emitted.iter().any(|c| matches!(
        c,
        DebugCommand::EvaluateWatchBatch { expressions, .. } if expressions == &["g_tick_count"]
    )));
    let svd_auto_regs: Vec<String> = emitted
        .iter()
        .filter_map(|c| match c {
            DebugCommand::ReadSvdRegisters { registers, .. } => {
                Some(registers.iter().map(|r| r.name.clone()).collect::<Vec<_>>())
            }
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(
        svd_auto_regs,
        ["SR"],
        "auto-read on expanded USART1 must never touch readAction register DR"
    );

    // Clicking explicit read on DR emits `explicit_user_confirm: true`
    click(vcx, "debug-svd-read-USART1-DR");
    let explicit_cmd = cmd_rx.try_recv().expect("explicit SVD read command");
    assert!(matches!(
        explicit_cmd,
        DebugCommand::ReadSvdRegisters { registers, .. }
            if registers.len() == 1 && registers[0].name == "DR" && registers[0].explicit_user_confirm
    ));

    // Deliver Watch, Memory, and SVD replies at Stop #1
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.apply_debug_event(
                DebugEvent::WatchBatchEvaluated {
                    frame: frame1,
                    results: vec![(
                        "g_tick_count".into(),
                        Ok(WatchEntrySnapshot {
                            expression: "g_tick_count".into(),
                            value: Some("10".into()),
                            type_name: Some("uint32_t".into()),
                            num_children: 0,
                            has_more: false,
                        }),
                    )],
                },
                window,
                cx,
            );
            w.apply_debug_event(
                DebugEvent::MemoryPageLoaded {
                    request_id: w.debug_panel.inspection.memory.request_id,
                    length: w.debug_panel.inspection.memory.page_size,
                    frame: frame1,
                    address_expr: "0x20000000".into(),
                    page_offset: 0,
                    result: Ok(MemoryPageData {
                        resolved_base_address: 0x2000_0000,
                        page_address: 0x2000_0000,
                        length: 32,
                        segments: vec![MemorySegment {
                            offset: 0,
                            bytes: vec![0x41, 0x4E, 0x49, 0x50, 0x0A, 0x00, 0x00, 0x00],
                        }],
                        unreadable_ranges: vec![(0x2000_0008, 0x2000_0020)],
                    }),
                },
                window,
                cx,
            );
            w.apply_debug_event(
                DebugEvent::SvdRegistersLoaded {
                    catalog_seq: w.debug_panel.inspection.svd.load_seq,
                    stop: stop1,
                    peripheral: "USART1".into(),
                    values: vec![("SR".into(), Ok(0x00C0))],
                },
                window,
                cx,
            );
        });
        window.render_frame(cx);
    });

    // Exercise Memory 3-view switcher & bilingual rendering
    click(vcx, "debug-tab-memory");
    click(vcx, "debug-inspection-collapse");
    vcx.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("debug-inspection").is_none());
        assert!(window.find("debug-continue").visible());
    });
    click(vcx, "debug-inspection-expand");
    click(vcx, "debug-mem-mode-word");
    click(vcx, "debug-mem-mode-ascii");
    click(vcx, "debug-mem-mode-hex");
    vcx.update(|window, cx| {
        crate::language::apply(LanguagePreference::English, cx);
        window.render_frame(cx);
        crate::language::apply(LanguagePreference::Chinese, cx);
        window.render_frame(cx);
    });

    // Resume target -> values must immediately freeze (`stale = true`) and active frame must clear!
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.apply_debug_event(DebugEvent::State(DebugState::Running), window, cx);
            assert!(w.debug_panel.inspection.frame.is_none());
            assert!(w.debug_panel.inspection.watch_stale);
            assert!(w.debug_panel.inspection.memory.stale);
            assert!(w.debug_panel.inspection.svd.values_stale);
        });
        window.render_frame(cx);
    });

    // Stop #2 in HardFault_Handler: Watch value changes (10 -> 11 => `changed = true`),
    // Overview auto-triggers `InspectFault`, and clicking Jump to PC opens `main.c:4`!
    let stop2 = StopId {
        session: TaskId(77),
        generation: 2,
    };
    let frame2 = FrameContext {
        stop: stop2,
        level: 0,
    };
    while cmd_rx.try_recv().is_ok() {}

    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.apply_debug_event(DebugEvent::State(DebugState::Halted), window, cx);
            w.apply_debug_event(
                DebugEvent::Stopped {
                    stop: stop2,
                    reason: "signal-received".into(),
                    source: None,
                },
                window,
                cx,
            );
            w.apply_debug_event(
                DebugEvent::WatchBatchEvaluated {
                    frame: frame2,
                    results: vec![(
                        "g_tick_count".into(),
                        Ok(WatchEntrySnapshot {
                            expression: "g_tick_count".into(),
                            value: Some("11".into()),
                            type_name: Some("uint32_t".into()),
                            num_children: 0,
                            has_more: false,
                        }),
                    )],
                },
                window,
                cx,
            );
            w.apply_debug_event(
                DebugEvent::Overview(
                    stop2,
                    StopOverview {
                        thread_id: Some("1".into()),
                        frames: Ok(vec![StackFrame {
                            level: 0,
                            function: Some("HardFault_Handler".into()),
                            address: Some("0x080001a0".into()),
                            source: None,
                        }]),
                        registers: Ok(vec![("xpsr".into(), "0x01000003".into())]),
                    },
                ),
                window,
                cx,
            );
        });
    });

    // Verify Watch change highlight and automatic InspectFault command
    wb.read_with(vcx, |w, _| {
        assert!(w.debug_panel.inspection.watch_entries[0].changed);
        assert!(!w.debug_panel.inspection.watch_stale);
        assert_eq!(w.debug_panel.inspection.fault.detected_at_stop, Some(stop2));
    });
    let mut stop2_cmds = Vec::new();
    while let Ok(cmd) = cmd_rx.try_recv() {
        stop2_cmds.push(cmd);
    }
    assert!(
        stop2_cmds
            .iter()
            .any(|c| matches!(c, DebugCommand::InspectFault(s) if *s == stop2)),
        "halting in HardFault_Handler must automatically trigger InspectFault"
    );

    // Deliver Fault snapshot + Live Watch & RTT stream, jump to faulting PC source line 4
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.apply_debug_event(
                DebugEvent::FaultInspected {
                    stop: stop2,
                    result: Ok(Box::new(FaultInspectionSnapshot {
                        report: FaultAnalysisReport {
                            exception: Some(CortexExceptionKind::HardFault),
                            exc_return: pinara_core::ExcReturnInfo::parse(0xFFFF_FFF9),
                            icsr: Some(3),
                            shcsr: Some(0),
                            cfsr: Some(1 << 25),
                            hfsr: Some(1 << 30),
                            valid_mmfar: None,
                            valid_bfar: None,
                            raw_mmfar: Some(0),
                            raw_bfar: Some(0),
                            causes: vec![FaultCauseId::HfsrForced, FaultCauseId::UfsrDivByZero],
                            stacked_frame: Ok(StackedExceptionFrame::from_words(
                                ExceptionStackKind::Msp,
                                0x2000_4FC0,
                                [1, 0, 0, 0, 0, 0x0800_0201, 0x0800_0124, 0x6100_0000],
                            )),
                            pc_precision: FaultPcPrecision::ExactFaultingInstruction,
                            stack_integrity_warning: None,
                        },
                        pc_location: Some(FaultSourceResolution {
                            address: 0x0800_0124,
                            function: Some("fault_here".into()),
                            instruction: Some("sdiv r0, r0, r1".into()),
                            source: Some(SourceLine {
                                path: main_c.clone(),
                                line: 4,
                            }),
                        }),
                        lr_location: None,
                    })),
                },
                window,
                cx,
            );
            w.apply_debug_event(
                DebugEvent::LiveWatchSampled {
                    timestamp_ms: 1000,
                    target_running: true,
                    samples: vec![LiveWatchSample {
                        expression: "g_tick_count".into(),
                        address: Some(0x2000_0004),
                        type_name: Some("uint32_t".into()),
                        value: Ok("42 (0x0000002A)".into()),
                    }],
                },
                window,
                cx,
            );
            w.apply_debug_event(
                DebugEvent::RttState(RttStatus::Running {
                    address: 0x2000_0400,
                    size: 256,
                    channel: 0,
                    tcp_port: 19021,
                    channels_info: "0 Terminal".into(),
                }),
                window,
                cx,
            );
            w.apply_debug_event(DebugEvent::RttData(b"hello rtt\n".to_vec()), window, cx);
        });
        window.render_frame(cx);
    });

    click(vcx, "debug-tab-live-rtt");
    click(vcx, "debug-tab-fault");
    click_in_inspection(vcx, "debug-fault-jump-pc");

    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, app| {
            w.active_tab().is_some_and(|t| {
                t.meta.path_key == FilePathKey::from_path(&main_c)
                    && t.editor.cursor_position(app).line + 1 == 4
            })
        })
    });
}

fn switch_f103_preset_and_build(
    wb: &gpui_kit::Entity<PinaraWorkbench>,
    vcx: &mut gpui_kit::VisualTestContext,
    preset: &str,
) -> BuildArtifact {
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.select_cmake_preset(preset.to_owned(), window, cx);
        });
    });
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| w.io_tasks.is_empty())
    });
    let prev_id = wb.read_with(vcx, |w, _| {
        w.last_build_run()
            .and_then(|r| r.artifact.as_ref())
            .map(|a| a.artifact_id.clone())
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.trigger_build(pinara_core::BuildActionKind::Build, window, cx);
        });
    });
    pump_until(vcx, 1800, |cx| {
        wb.read_with(cx, |w, _| {
            !w.is_building()
                && w.flash_inputs().is_ok_and(|(a, _, _)| {
                    a.configure_preset == preset
                        && Some(a.artifact_id.as_str()) != prev_id.as_deref()
                })
        })
    });
    wb.read_with(vcx, |w, _| w.flash_inputs().unwrap().0.clone())
}

fn restore_default_f103_debug_firmware(
    wb: &gpui_kit::Entity<PinaraWorkbench>,
    vcx: &mut gpui_kit::VisualTestContext,
) {
    let artifact = switch_f103_preset_and_build(wb, vcx, "Debug");
    let store = wb.read_with(vcx, |w, _| w.flash_store.clone());
    open_fixture_panel(wb, vcx, "btn-toolbar-flash");
    click(vcx, "flash-start-button");
    pump_until(vcx, 1800, |cx| {
        store
            .latest_for_workspace_sync(&artifact.workspace_root)
            .ok()
            .flatten()
            .is_some_and(|r| r.artifact_id == artifact.artifact_id)
            && wb.read_with(cx, |w, _| {
                w.runtime.device_locks().active_leases().is_empty()
            })
    });
    let rec = store
        .latest_for_workspace_sync(&artifact.workspace_root)
        .unwrap()
        .expect("restored Debug flash record");
    assert!(rec.is_verified_success(), "{rec:?}");
    eprintln!(
        "[restore Debug] {} ({}) verified OK in {} ms, locks=0",
        artifact.artifact_id, artifact.elf_sha256, rec.duration_ms
    );
}

fn drain_mi_lines(rx: &mut mpsc::UnboundedReceiver<String>) -> Vec<String> {
    let mut lines = Vec::new();
    while let Ok(line) = rx.try_recv() {
        lines.push(line);
    }
    lines
}

fn extract_mi_memory_read_addrs(lines: &[String]) -> Vec<u64> {
    let mut addrs = Vec::new();
    for line in lines {
        if let Some((_, rest)) = line.split_once("-data-read-memory-bytes ")
            && let Some(first_arg) = rest.split_whitespace().next()
        {
            let clean = first_arg.trim_matches('"');
            if let Some(hex) = clean
                .strip_prefix("0x")
                .or_else(|| clean.strip_prefix("0X"))
                && let Ok(addr) = u64::from_str_radix(hex, 16)
            {
                addrs.push(addr);
            }
        }
    }
    addrs
}

fn set_svd_filter(
    wb: &gpui_kit::Entity<PinaraWorkbench>,
    vcx: &mut gpui_kit::VisualTestContext,
    query: &str,
) {
    use gpui_kit::{Focusable as _, test::TestWindowExt as _};
    vcx.update(|window, cx| {
        let input = wb
            .read(cx)
            .debug_panel
            .inspection
            .svd_filter_input
            .clone()
            .expect("svd_filter_input");
        input.update(cx, |i, cx| i.set_value(query.to_owned(), window, cx));
        window.focus(&input.focus_handle(cx), cx);
    });
    vcx.simulate_keystrokes("enter");
    vcx.update(|window, cx| window.render_frame(cx));
}

fn click_in_inspection(vcx: &mut gpui_kit::VisualTestContext, selector: &'static str) {
    use gpui_kit::{ElementId, ScrollDelta, point, px, test::TestWindowExt as _};
    const CANDIDATE_ANCHORS: &[&str] = &[
        "debug-live-toggle",
        "debug-live-add",
        "debug-rtt-toggle",
        "debug-rtt-follow",
        "debug-fault-analyze",
        "debug-fault-jump-pc",
        "debug-svd-browse",
    ];
    vcx.update(|window, cx| {
        window.render_frame(cx);
        if !window.find(selector).visible() {
            let find_visible_anchor = |w: &gpui_kit::Window| -> Option<&'static str> {
                CANDIDATE_ANCHORS.iter().copied().find(|&id| {
                    w.try_find(ElementId::Name(id.into()))
                        .is_some_and(|s| s.visible())
                })
            };
            if let Some(anchor) = find_visible_anchor(window) {
                window.scroll(anchor, ScrollDelta::Pixels(point(px(0.), px(2400.))), cx);
                window.render_frame(cx);
            }
            for _ in 0..20 {
                if window.find(selector).visible() {
                    break;
                }
                let Some(anchor) = find_visible_anchor(window) else {
                    break;
                };
                window.scroll(anchor, ScrollDelta::Pixels(point(px(0.), px(-160.))), cx);
                window.render_frame(cx);
            }
        }
        window.click(selector, cx);
    });
}

#[gpui_kit::test]
#[ignore = "exercises D2-03 Watch/Memory and D2-04 real Keil STM32F103xx.svd on connected F103 + ST-LINK, then restores Debug firmware"]
fn d2_03_04_workbench_f103_watch_memory_and_svd_board(cx: &mut TestAppContext) {
    use gpui_kit::Focusable as _;
    use pinara_core::SvdReadSafety;
    use pinara_engine::debug::MemoryViewMode;

    let svd_raw = std::env::var("PINARA_TEST_F103_SVD").unwrap_or_else(|_| {
        "E:/Keil_v5/ARM/Packs/Keil/STM32F1xx_DFP/2.4.1/SVD/STM32F103xx.svd".into()
    });
    let svd_path = std::path::PathBuf::from(&svd_raw);
    assert!(
        svd_path.is_file(),
        "real STM32F103xx.svd not found at {}",
        svd_path.display()
    );

    let (wb, vcx) = f103_workbench("d2-03-04", cx);
    let mut mi_rx = vcx.update(|_, cx| wb.update(cx, |w, _| w.attach_debug_mi_observer()));
    let lw_artifact = switch_f103_preset_and_build(&wb, vcx, "LiveWatchRtt");
    let project_root = lw_artifact.workspace_root.clone();
    let project_toml_before =
        std::fs::read_to_string(project_root.join(".pinara/project.toml")).unwrap();
    eprintln!(
        "[D2-03/04 LiveWatchRtt] {} · {}",
        lw_artifact.artifact_id, lw_artifact.elf_sha256
    );

    open_fixture_panel(&wb, vcx, "btn-toolbar-debug");

    // Load real Keil STM32F103xx.svd and configure persistent Watch expressions before launch
    let paged_expr = "*(uint8_t (*)[24])&g_pinara_live_telemetry";
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.select_local_svd_path(svd_path.clone(), true, window, cx);
            for expr in [
                "g_boot_magic",
                "g_tick_count",
                "g_last_sum",
                "base",
                "step",
                "g_pinara_live_telemetry.triangle_wave",
                "g_pinara_live_telemetry.ring_history",
                paged_expr,
                "g_pinara_rtt_cb.up[0].write_offset",
            ] {
                w.add_watch_expression(expr.to_owned(), cx);
            }
            w.toggle_breakpoint(
                SourceLine {
                    path: project_root.join("main.c"),
                    line: 19,
                },
                cx,
            );
        });
    });
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| w.debug_panel.inspection.svd.catalog.is_some())
    });

    // Launch session -> stops at `main` (`main.c:23`, `g_tick_count == 0`)
    click(vcx, "debug-launch");
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| {
            assert!(w.debug_panel.task.is_some(), "{}", w.debug_panel.status);
            w.debug_panel.stopped.as_ref().is_some_and(|s| s.line == 23)
                && !w.debug_panel.pending
                && w.debug_panel
                    .inspection
                    .watch_entries
                    .iter()
                    .all(|e| e.last_result.is_some())
        })
    });
    assert!(wb.read_with(vcx, |w, _| w.debug_panel.verification
        == Verification::Passed));

    // Continue to Stop #1 at `main.c:19` inside `pinara_accumulate` (`g_tick_count == 1`, `base == 0`, `step == 3`)
    click(vcx, "debug-continue");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            let p = &w.debug_panel;
            p.stopped.as_ref().is_some_and(|s| s.line == 19)
                && !p.pending
                && p.inspection.overview.is_some()
                && p.inspection
                    .watch_entries
                    .iter()
                    .all(|e| e.evaluated_stop == p.inspection.frame.map(|f| f.stop))
        })
    });
    wb.read_with(vcx, |w, _| {
        let entries = &w.debug_panel.inspection.watch_entries;
        let val = |expr: &str| {
            entries
                .iter()
                .find(|e| e.expression == expr)
                .unwrap()
                .last_result
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap()
                .value
                .clone()
                .unwrap()
        };
        assert_eq!(val("g_boot_magic"), "1346981441");
        assert_eq!(val("g_tick_count"), "1");
        assert_eq!(val("g_last_sum"), "0");
        assert_eq!(val("base"), "0");
        assert_eq!(val("step"), "3");
        assert!(
            entries
                .iter()
                .find(|e| e.expression == "g_tick_count")
                .unwrap()
                .changed
        );
        eprintln!(
            "[Stop #1 @ main.c:19] g_tick_count={}, g_last_sum={}, base={}, step={}",
            val("g_tick_count"),
            val("g_last_sum"),
            val("base"),
            val("step")
        );
    });

    // Switch active stack frame to #1 (`main` @ `main.c:26`) -> Watch re-evaluates in frame #1 (`base` out of scope, `step == 3`)
    click(vcx, "debug-frame-1");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            w.debug_panel.inspection.frame.is_some_and(|f| f.level == 1)
                && w.debug_panel.inspection.watch_entries[3]
                    .last_result
                    .as_ref()
                    .is_some_and(Result::is_err)
        })
    });
    wb.read_with(vcx, |w, _| {
        let entries = &w.debug_panel.inspection.watch_entries;
        assert!(entries[3].last_result.as_ref().unwrap().is_err());
        assert_eq!(
            entries[4]
                .last_result
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap()
                .value
                .as_deref(),
            Some("3")
        );
    });
    click(vcx, "debug-frame-0");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            w.debug_panel.inspection.frame.is_some_and(|f| f.level == 0)
                && w.debug_panel.inspection.watch_entries[3]
                    .last_result
                    .as_ref()
                    .is_some_and(|r| r.as_ref().is_ok_and(|s| s.value.as_deref() == Some("0")))
        })
    });

    // Expand 24-element Watch array view -> verify page 0 (0..16, has_more=true) & page 1 (16..24, has_more=false)
    let paged_key = crate::app::debug::inspection::WatchNodeKey::root(paged_expr);
    let paged_next_btn: &'static str =
        Box::leak(format!("debug-watch-next-{}", paged_key.dom_id()).into_boxed_str());
    click(vcx, "debug-watch-expand-7");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            w.debug_panel
                .inspection
                .watch_expanded
                .get(&paged_key)
                .and_then(|n| n.page.as_ref())
                .is_some_and(|p| p.as_ref().is_ok_and(|pg| pg.offset == 0))
        })
    });
    wb.read_with(vcx, |w, _| {
        let pg = w
            .debug_panel
            .inspection
            .watch_expanded
            .get(&paged_key)
            .unwrap()
            .page
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap();
        assert_eq!(pg.children.len(), 16);
        assert!(pg.has_more);
    });
    click(vcx, paged_next_btn);
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            w.debug_panel
                .inspection
                .watch_expanded
                .get(&paged_key)
                .and_then(|n| n.page.as_ref())
                .is_some_and(|p| p.as_ref().is_ok_and(|pg| pg.offset == 16))
        })
    });
    wb.read_with(vcx, |w, _| {
        let pg = w
            .debug_panel
            .inspection
            .watch_expanded
            .get(&paged_key)
            .unwrap()
            .page
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap();
        assert_eq!(pg.children.len(), 8);
        assert!(!pg.has_more);
        eprintln!(
            "[Watch Pagination] page0=0..16 (has_more=true) -> page1=16..24 (len=8, has_more=false)"
        );
    });

    // Continue to Stop #2 at `main.c:19` (`g_tick_count == 2`, after tick 1 executed `pinara_diag_on_tick(1, 3)`)
    click(vcx, "debug-continue");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            let p = &w.debug_panel;
            p.stopped.as_ref().is_some_and(|s| s.line == 19)
                && !p.pending
                && p.inspection.watch_entries[1]
                    .last_result
                    .as_ref()
                    .is_some_and(|r| r.as_ref().is_ok_and(|s| s.value.as_deref() == Some("2")))
                && p.inspection
                    .watch_entries
                    .iter()
                    .all(|e| e.evaluated_stop == p.inspection.frame.map(|f| f.stop))
        })
    });
    click(vcx, "debug-watch-expand-6");
    let ring_key =
        crate::app::debug::inspection::WatchNodeKey::root("g_pinara_live_telemetry.ring_history");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            w.debug_panel
                .inspection
                .watch_expanded
                .get(&ring_key)
                .and_then(|n| n.page.as_ref())
                .is_some()
        })
    });
    wb.read_with(vcx, |w, _| {
        let entries = &w.debug_panel.inspection.watch_entries;
        let find_e = |expr: &str| entries.iter().find(|e| e.expression == expr).unwrap();
        assert!(find_e("g_tick_count").changed);
        assert!(find_e("g_last_sum").changed);
        assert!(find_e("g_pinara_live_telemetry.triangle_wave").changed);
        assert_eq!(
            find_e("g_last_sum")
                .last_result
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap()
                .value
                .as_deref(),
            Some("3")
        );
        assert_eq!(
            find_e("g_pinara_live_telemetry.triangle_wave")
                .last_result
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap()
                .value
                .as_deref(),
            Some("1")
        );
        let rtt_wr: u32 = find_e("g_pinara_rtt_cb.up[0].write_offset")
            .last_result
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap()
            .value
            .as_deref()
            .unwrap()
            .parse()
            .unwrap();
        assert!(rtt_wr > 0, "first RTT telemetry frame must already be in ring buffer");
        let ring_pg = w
            .debug_panel
            .inspection
            .watch_expanded
            .get(&ring_key)
            .unwrap()
            .page
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap();
        assert_eq!(ring_pg.children.len(), 8);
        assert_eq!(ring_pg.children[0].value.as_deref(), Some("3"));
        eprintln!(
            "[Stop #2 @ main.c:19] g_tick_count=2 (changed), g_last_sum=3 (changed), wave=1, ring_history[0]=3, rtt_wr={rtt_wr}"
        );
    });

    // D2-03 Memory Inspector: SRAM 0x20000000 across Hex16 / Word32 / Ascii + Append Page + `&g_pinara_rtt_cb`
    click(vcx, "debug-tab-memory");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            !w.debug_panel.inspection.memory.loading
                && w.debug_panel.inspection.memory.pages.contains_key(&0)
        })
    });
    click(vcx, "debug-mem-mode-word");
    click(vcx, "debug-mem-mode-ascii");
    click(vcx, "debug-mem-mode-hex");
    click(vcx, "debug-mem-append");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            !w.debug_panel.inspection.memory.loading
                && w.debug_panel.inspection.memory.pages.len() == 2
        })
    });
    wb.read_with(vcx, |w, _| {
        let p0 = w
            .debug_panel
            .inspection
            .memory
            .pages
            .get(&0)
            .unwrap()
            .as_ref()
            .unwrap();
        assert_eq!(p0.resolved_base_address, 0x2000_0000);
        assert!(p0.unreadable_ranges.is_empty());
        let word_row0 = &p0.format_rows(MemoryViewMode::Word32)[0];
        assert_eq!(word_row0.data_column, "50494E41 00000002 00000003 4C495645");
        let hex_row0 = &p0.format_rows(MemoryViewMode::Hex16)[0];
        assert!(hex_row0.data_column.starts_with("41 4E 49 50"));
        assert!(hex_row0.ascii_column.starts_with("ANIP"));
        assert!(hex_row0.ascii_column.ends_with("EVIL"));
        let ascii_rows = p0.format_rows(MemoryViewMode::Ascii);
        let joined_ascii: String = ascii_rows.iter().map(|r| r.data_column.as_str()).collect();
        assert!(
            joined_ascii.contains("[PINARA-RTT] seq=1 tick=1 sum=3 wave=1"),
            "SRAM RTT up[0] buffer @ 0x200000b0 must be visible in Ascii view: {joined_ascii}"
        );
        eprintln!(
            "[Memory 0x20000000] Word32[0]='{}' · Hex16.ascii='{}'",
            word_row0.data_column, hex_row0.ascii_column
        );
    });

    vcx.update(|window, cx| {
        let mem_in = wb
            .read(cx)
            .debug_panel
            .inspection
            .memory_input
            .clone()
            .unwrap();
        mem_in.update(cx, |i, cx| i.set_value("&g_pinara_rtt_cb", window, cx));
        window.focus(&mem_in.focus_handle(cx), cx);
    });
    click(vcx, "debug-memory-go");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            !w.debug_panel.inspection.memory.loading
                && w.debug_panel
                    .inspection
                    .memory
                    .pages
                    .get(&0)
                    .is_some_and(|r| {
                        r.as_ref()
                            .is_ok_and(|p| p.resolved_base_address == 0x2000_02f0)
                    })
        })
    });
    wb.read_with(vcx, |w, _| {
        let cb_page = w
            .debug_panel
            .inspection
            .memory
            .pages
            .get(&0)
            .unwrap()
            .as_ref()
            .unwrap();
        assert!(
            cb_page.format_rows(MemoryViewMode::Hex16)[0]
                .ascii_column
                .starts_with("SEGGER RTT")
        );
    });

    // D2-04 Real Keil STM32F103xx.svd: On-demand RCC, GPIOA, USART1 expansion & concrete MI read address assertions
    let _ = drain_mi_lines(&mut mi_rx);
    click(vcx, "debug-tab-svd");
    assert!(
        extract_mi_memory_read_addrs(&drain_mi_lines(&mut mi_rx)).is_empty(),
        "opening SVD tab without expanding peripherals must issue 0 MI memory reads"
    );

    // 1) Filter & expand RCC (0x40021000)
    set_svd_filter(&wb, vcx, "RCC");
    click_in_inspection(vcx, "debug-svd-periph-RCC");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            w.debug_panel
                .inspection
                .svd
                .register_values
                .get("RCC")
                .is_some_and(|m| m.len() == 10)
        })
    });
    let rcc_mi_addrs = extract_mi_memory_read_addrs(&drain_mi_lines(&mut mi_rx));
    assert_eq!(
        rcc_mi_addrs,
        [
            0x4002_1000,
            0x4002_1004,
            0x4002_1008,
            0x4002_100c,
            0x4002_1010,
            0x4002_1014,
            0x4002_1018,
            0x4002_101c,
            0x4002_1020,
            0x4002_1024,
        ]
    );
    wb.read_with(vcx, |w, _| {
        let rcc = w
            .debug_panel
            .inspection
            .svd
            .register_values
            .get("RCC")
            .unwrap();
        let cr = *rcc.get("CR").unwrap().as_ref().unwrap();
        let ahbenr = *rcc.get("AHBENR").unwrap().as_ref().unwrap();
        assert_eq!(cr & 0x03, 0x03, "HSI must be ON and RDY: CR=0x{cr:08x}");
        assert_eq!(
            ahbenr, 0x0000_0014,
            "SRAMEN|FLITFEN expected: AHBENR=0x{ahbenr:08x}"
        );
        eprintln!("[SVD RCC] MI addrs={rcc_mi_addrs:#x?} · CR=0x{cr:08X} · AHBENR=0x{ahbenr:08X}");
    });

    // 2) Filter & expand GPIOA (0x40010800) -> must read CRL/CRH/IDR/ODR/LCKR and skip write-only BSRR (0x40010810) & BRR (0x40010814)
    set_svd_filter(&wb, vcx, "GPIOA");
    click_in_inspection(vcx, "debug-svd-periph-GPIOA");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            w.debug_panel
                .inspection
                .svd
                .register_values
                .get("GPIOA")
                .is_some_and(|m| m.len() == 5)
        })
    });
    let gpioa_mi_addrs = extract_mi_memory_read_addrs(&drain_mi_lines(&mut mi_rx));
    assert_eq!(
        gpioa_mi_addrs,
        [
            0x4001_0800,
            0x4001_0804,
            0x4001_0808,
            0x4001_080c,
            0x4001_0818,
        ],
        "GPIOA auto-read must exclude write-only BSRR (0x40010810) and BRR (0x40010814)"
    );
    eprintln!("[SVD GPIOA] MI addrs={gpioa_mi_addrs:#x?}");

    // 3) Filter & expand USART1 (0x40013800) -> real Keil SVD lacks <readAction> on DR (0x40013804), heuristic MUST block auto-read!
    set_svd_filter(&wb, vcx, "USART1");
    click_in_inspection(vcx, "debug-svd-periph-USART1");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            w.debug_panel
                .inspection
                .svd
                .register_values
                .get("USART1")
                .is_some_and(|m| m.len() == 6)
        })
    });
    let usart1_mi_addrs = extract_mi_memory_read_addrs(&drain_mi_lines(&mut mi_rx));
    assert_eq!(
        usart1_mi_addrs,
        [
            0x4001_3800,
            0x4001_3808,
            0x4001_380c,
            0x4001_3810,
            0x4001_3814,
            0x4001_3818,
        ],
        "USART1 auto-read must NEVER read unannotated DR @ 0x40013804"
    );
    assert!(!usart1_mi_addrs.contains(&0x4001_3804));
    wb.read_with(vcx, |w, _| {
        let usart1_def = w
            .debug_panel
            .inspection
            .svd
            .cached_peripherals
            .get("USART1")
            .unwrap()
            .as_ref()
            .unwrap();
        let dr_def = usart1_def
            .registers
            .iter()
            .find(|r| r.name == "DR")
            .unwrap();
        assert_eq!(
            dr_def.read_action, None,
            "real Keil STM32F103xx.svd omits <readAction>"
        );
        assert_eq!(
            dr_def.read_safety(),
            SvdReadSafety::HeuristicSideEffectGuarded
        );
        assert!(
            !w.debug_panel
                .inspection
                .svd
                .register_values
                .get("USART1")
                .unwrap()
                .contains_key("DR")
        );
    });
    eprintln!("[SVD USART1 auto] MI addrs={usart1_mi_addrs:#x?} (0x40013804 DR excluded!)");

    // Explicit click on `debug-svd-read-USART1-DR` reads 0x40013804 exactly once
    click_in_inspection(vcx, "debug-svd-read-USART1-DR");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            w.debug_panel
                .inspection
                .svd
                .register_values
                .get("USART1")
                .is_some_and(|m| m.contains_key("DR"))
        })
    });
    let explicit_dr_addrs = extract_mi_memory_read_addrs(&drain_mi_lines(&mut mi_rx));
    assert_eq!(explicit_dr_addrs, [0x4001_3804]);

    // Remove breakpoint and Continue -> Running state must immediately freeze Watch, Memory, and SVD values!
    click(vcx, "debug-bp-remove-0");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| w.debug_panel.breakpoints.is_empty())
    });
    click(vcx, "debug-continue");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| w.debug_panel.state == Some(DebugState::Running))
    });
    wb.read_with(vcx, |w, _| {
        let ins = &w.debug_panel.inspection;
        assert!(ins.frame.is_none());
        assert!(ins.watch_stale && ins.memory.stale && ins.svd.values_stale);
        assert!(!ins.watch_entries.is_empty());
        assert!(!ins.memory.pages.is_empty());
        assert!(!ins.svd.register_values.is_empty());
    });

    // Disconnect & verify persistence + lock release, then restore default Debug heartbeat firmware
    click(vcx, "debug-stop-resume");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.debug_panel.task.is_none())
    });
    assert!(wb.read_with(vcx, |w, _| {
        w.runtime.device_locks().active_leases().is_empty()
    }));

    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| w.open_folder(project_root.clone(), window, cx));
    });
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| w.debug_panel.inspection.watch_entries.len() == 9)
    });
    assert_eq!(
        std::fs::read_to_string(project_root.join(".pinara/project.toml")).unwrap(),
        project_toml_before,
        "Watch/Memory/SVD persistence must stay out of Git-tracked .pinara/project.toml"
    );

    restore_default_f103_debug_firmware(&wb, vcx);
}

#[gpui_kit::test]
#[ignore = "exercises D2-05 HardFault (DivZero & UDF), non-halting Live Watch, and bidirectional RTT on connected F103 + ST-LINK, then restores Debug firmware"]
fn d2_05_workbench_f103_hardfault_live_watch_and_rtt_board(cx: &mut TestAppContext) {
    use gpui_kit::Focusable as _;
    use pinara_core::{CortexExceptionKind, ExceptionStackKind, FaultCauseId, FaultPcPrecision};
    use pinara_engine::debug::RttStatus;

    let (wb, vcx) = f103_workbench("d2-05", cx);
    let mut mi_rx = vcx.update(|_, cx| wb.update(cx, |w, _| w.attach_debug_mi_observer()));

    // =========================================================================
    // 1. HardFaultDivZero (`SCB->CCR.DIV_0_TRP` + `udiv` @ `pinara_f103_diag.c:210`)
    // =========================================================================
    let div0_art = switch_f103_preset_and_build(&wb, vcx, "HardFaultDivZero");
    let diag_c = div0_art.workspace_root.join("pinara_f103_diag.c");
    eprintln!(
        "[D2-05 HardFaultDivZero] {} · {}",
        div0_art.artifact_id, div0_art.elf_sha256
    );
    open_fixture_panel(&wb, vcx, "btn-toolbar-debug");
    click(vcx, "debug-launch");
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| {
            assert!(w.debug_panel.task.is_some(), "{}", w.debug_panel.status);
            w.debug_panel.stopped.as_ref().is_some_and(|s| s.line == 23) && !w.debug_panel.pending
        })
    });
    assert!(wb.read_with(vcx, |w, _| w.debug_panel.verification
        == Verification::Passed));

    click(vcx, "debug-continue");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| w.debug_panel.state == Some(DebugState::Running))
    });
    std::thread::sleep(std::time::Duration::from_millis(40));
    click(vcx, "debug-interrupt");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            w.debug_panel.state == Some(DebugState::Halted)
                && !w.debug_panel.inspection.fault.loading
                && w.debug_panel.inspection.fault.snapshot.is_some()
        })
    });
    assert_eq!(
        submit_expression(&wb, vcx, "g_pinara_fault_snapshot.magic").unwrap(),
        "1179407409" // 0x464C5431 ("FLT1")
    );
    let div0_snap_pc: u32 = submit_expression(&wb, vcx, "g_pinara_fault_snapshot.stacked_pc")
        .unwrap()
        .parse()
        .unwrap();
    wb.read_with(vcx, |w, _| {
        let frames = w
            .debug_panel
            .inspection
            .overview
            .as_ref()
            .unwrap()
            .frames
            .as_ref()
            .unwrap();
        assert_eq!(frames[0].function.as_deref(), Some("HardFault_Handler"));
        assert!(
            frames
                .iter()
                .any(|f| f.function.as_deref() == Some("pinara_fault_trigger_div_zero")),
            "unwound stack frames: {frames:?}"
        );

        let snap = w
            .debug_panel
            .inspection
            .fault
            .snapshot
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap();
        let rep = &snap.report;
        assert_eq!(rep.exception, Some(CortexExceptionKind::HardFault));
        assert_eq!(rep.hfsr, Some(0x4000_0000));
        assert_eq!(rep.cfsr, Some(0x0200_0000));
        assert_eq!(rep.valid_mmfar, None);
        assert_eq!(rep.valid_bfar, None);
        assert_eq!(rep.exc_return.map(|e| e.raw), Some(0xFFFF_FFF9));
        assert!(rep.causes.contains(&FaultCauseId::HfsrForced));
        assert!(rep.causes.contains(&FaultCauseId::UfsrDivByZero));
        assert_eq!(rep.pc_precision, FaultPcPrecision::ExactFaultingInstruction);

        let sf = rep.stacked_frame.as_ref().unwrap();
        assert_eq!(sf.stack_kind, ExceptionStackKind::Msp);
        assert_eq!(sf.r0, 0x5049_4E41);
        assert_eq!(sf.r1, 0);
        assert_eq!(sf.pc, div0_snap_pc);

        let pc_loc = snap.pc_location.as_ref().expect("PC source location");
        assert_eq!(
            pc_loc.function.as_deref(),
            Some("pinara_fault_trigger_div_zero")
        );
        assert!(
            pc_loc
                .instruction
                .as_deref()
                .is_some_and(|i| i.contains("udiv")),
            "expected udiv instruction, got {:?}",
            pc_loc.instruction
        );
        assert_eq!(pc_loc.source.as_ref().unwrap().line, 210);

        let lr_loc = snap.lr_location.as_ref().expect("LR call-site location");
        assert_eq!(lr_loc.function.as_deref(), Some("pinara_diag_on_tick"));
        assert_eq!(lr_loc.source.as_ref().unwrap().line, 298);
        eprintln!(
            "[HardFaultDivZero] CFSR=0x{:08X} HFSR=0x{:08X} SP=0x{:08X} PC=0x{:08X} ({:?} @ line {}) LR=0x{:08X} (line {})",
            rep.cfsr.unwrap(),
            rep.hfsr.unwrap(),
            sf.frame_sp,
            sf.pc,
            pc_loc.instruction,
            pc_loc.source.as_ref().unwrap().line,
            sf.lr,
            lr_loc.source.as_ref().unwrap().line
        );
    });
    click(vcx, "debug-tab-fault");
    click_in_inspection(vcx, "debug-fault-jump-pc");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, app| {
            w.active_tab().is_some_and(|t| {
                t.meta.path_key == FilePathKey::from_path(&diag_c)
                    && t.editor.cursor_position(app).line + 1 == 210
            })
        })
    });
    click(vcx, "debug-stop-halt");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.debug_panel.task.is_none())
    });

    // =========================================================================
    // 2. HardFaultUdf (`udf #0` @ `pinara_f103_diag.c:218`)
    // =========================================================================
    let udf_art = switch_f103_preset_and_build(&wb, vcx, "HardFaultUdf");
    eprintln!(
        "[D2-05 HardFaultUdf] {} · {}",
        udf_art.artifact_id, udf_art.elf_sha256
    );
    open_fixture_panel(&wb, vcx, "btn-toolbar-debug");
    click(vcx, "debug-launch");
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| {
            assert!(w.debug_panel.task.is_some(), "{}", w.debug_panel.status);
            w.debug_panel.stopped.as_ref().is_some_and(|s| s.line == 23) && !w.debug_panel.pending
        })
    });
    click(vcx, "debug-continue");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| w.debug_panel.state == Some(DebugState::Running))
    });
    std::thread::sleep(std::time::Duration::from_millis(40));
    click(vcx, "debug-interrupt");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            w.debug_panel.state == Some(DebugState::Halted)
                && !w.debug_panel.inspection.fault.loading
                && w.debug_panel.inspection.fault.snapshot.is_some()
        })
    });
    wb.read_with(vcx, |w, _| {
        let snap = w
            .debug_panel
            .inspection
            .fault
            .snapshot
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap();
        let rep = &snap.report;
        assert_eq!(rep.exception, Some(CortexExceptionKind::HardFault));
        assert_eq!(rep.hfsr, Some(0x4000_0000));
        assert_eq!(rep.cfsr, Some(0x0001_0000));
        assert!(rep.causes.contains(&FaultCauseId::HfsrForced));
        assert!(rep.causes.contains(&FaultCauseId::UfsrUndefInstr));
        let sf = rep.stacked_frame.as_ref().unwrap();
        let pc_loc = snap.pc_location.as_ref().expect("UDF PC source location");
        assert_eq!(
            pc_loc.function.as_deref(),
            Some("pinara_fault_trigger_udf")
        );
        assert!(
            pc_loc
                .instruction
                .as_deref()
                .is_some_and(|i| i.contains("udf")),
            "expected udf instruction, got {:?}",
            pc_loc.instruction
        );
        assert_eq!(pc_loc.source.as_ref().unwrap().line, 218);
        let lr_loc = snap.lr_location.as_ref().expect("UDF LR location");
        assert_eq!(lr_loc.source.as_ref().unwrap().line, 302);
        eprintln!(
            "[HardFaultUdf] CFSR=0x{:08X} HFSR=0x{:08X} SP=0x{:08X} PC=0x{:08X} ({:?} @ line {}) LR=0x{:08X} (line {})",
            rep.cfsr.unwrap(),
            rep.hfsr.unwrap(),
            sf.frame_sp,
            sf.pc,
            pc_loc.instruction,
            pc_loc.source.as_ref().unwrap().line,
            sf.lr,
            lr_loc.source.as_ref().unwrap().line
        );
    });
    click(vcx, "debug-tab-fault");
    click_in_inspection(vcx, "debug-fault-jump-pc");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, app| {
            w.active_tab().is_some_and(|t| {
                t.meta.path_key == FilePathKey::from_path(&diag_c)
                    && t.editor.cursor_position(app).line + 1 == 218
            })
        })
    });
    click(vcx, "debug-stop-halt");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.debug_panel.task.is_none())
    });

    // =========================================================================
    // 3. LiveWatchRtt: Non-Halting Live Watch (including struct members added while Running) + Bidirectional RTT
    // =========================================================================
    let live_art = switch_f103_preset_and_build(&wb, vcx, "LiveWatchRtt");
    eprintln!(
        "[D2-05 LiveWatchRtt] {} · {}",
        live_art.artifact_id, live_art.elf_sha256
    );
    open_fixture_panel(&wb, vcx, "btn-toolbar-debug");
    click(vcx, "debug-launch");
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| {
            assert!(w.debug_panel.task.is_some(), "{}", w.debug_panel.status);
            w.debug_panel.stopped.as_ref().is_some_and(|s| s.line == 23) && !w.debug_panel.pending
        })
    });

    // Resume target to full-speed Running BEFORE adding Live Watch variables or starting RTT!
    click(vcx, "debug-continue");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| w.debug_panel.state == Some(DebugState::Running))
    });
    std::thread::sleep(std::time::Duration::from_millis(25));
    let _ = drain_mi_lines(&mut mi_rx);

    click(vcx, "debug-tab-live-rtt");
    vcx.update(|_, cx| {
        wb.update(cx, |w, cx| {
            for expr in [
                "g_tick_count",
                "g_last_sum",
                "g_pinara_live_telemetry.sample_seq",
                "g_pinara_live_telemetry.triangle_wave",
                "g_pinara_live_telemetry.phase_bucket",
                "g_pinara_live_telemetry.rtt_rx_bytes",
                "g_pinara_live_telemetry.rtt_last_rx_byte",
            ] {
                w.add_live_watch_expression(expr.to_owned(), cx);
            }
        });
    });
    click(vcx, "debug-live-rate-100");
    click(vcx, "debug-live-toggle");

    let parse_u32_sample =
        |s: &str| -> u32 { s.split_whitespace().next().unwrap().parse::<u32>().unwrap() };

    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            assert_eq!(w.debug_panel.state, Some(DebugState::Running));
            let lw = &w.debug_panel.inspection.live_watch;
            lw.target_running
                && lw
                    .entries
                    .iter()
                    .all(|e| e.last_value.as_ref().is_some_and(Result::is_ok))
        })
    });
    let (tick_sample_1, seq_sample_1, ts_1) = wb.read_with(vcx, |w, _| {
        let lw = &w.debug_panel.inspection.live_watch;
        let val = |expr: &str| {
            lw.entries
                .iter()
                .find(|e| e.expression == expr)
                .unwrap()
                .last_value
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap()
                .clone()
        };
        let t1 = parse_u32_sample(&val("g_tick_count"));
        let s1 = parse_u32_sample(&val("g_pinara_live_telemetry.sample_seq"));
        let wave = parse_u32_sample(&val("g_pinara_live_telemetry.triangle_wave"));
        let bucket = parse_u32_sample(&val("g_pinara_live_telemetry.phase_bucket"));
        assert!(wave <= 100, "triangle_wave out of 0..=100: {wave}");
        assert!(bucket <= 3, "phase_bucket out of 0..=3: {bucket}");
        (t1, s1, lw.last_timestamp_ms.unwrap())
    });

    // Wait for a subsequent non-halting sample and prove monotonic growth with ZERO MI interruption
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            assert_eq!(w.debug_panel.state, Some(DebugState::Running));
            let lw = &w.debug_panel.inspection.live_watch;
            lw.last_timestamp_ms.is_some_and(|ts| ts > ts_1)
                && lw.entries[0]
                    .last_value
                    .as_ref()
                    .and_then(|r| r.as_ref().ok())
                    .is_some_and(|v| parse_u32_sample(v) > tick_sample_1)
        })
    });
    wb.read_with(vcx, |w, _| {
        let lw = &w.debug_panel.inspection.live_watch;
        let t2 = parse_u32_sample(lw.entries[0].last_value.as_ref().unwrap().as_ref().unwrap());
        let sum2 = parse_u32_sample(lw.entries[1].last_value.as_ref().unwrap().as_ref().unwrap());
        let s2 = parse_u32_sample(lw.entries[2].last_value.as_ref().unwrap().as_ref().unwrap());
        assert!(t2 > tick_sample_1 && s2 > seq_sample_1);
        assert!(
            lw.entries[2].address == Some(0x2000_0014)
                && lw.entries[3].address == Some(0x2000_0020)
                && lw.entries[4].address == Some(0x2000_0024)
        );
        eprintln!(
            "[Live Watch Running] tick: {tick_sample_1} -> {t2}, sum={sum2}, sample_seq: {seq_sample_1} -> {s2}"
        );
    });

    // Start RTT while target remains Running
    click_in_inspection(vcx, "debug-rtt-toggle");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            assert_eq!(w.debug_panel.state, Some(DebugState::Running));
            matches!(
                w.debug_panel.inspection.rtt.status,
                RttStatus::Running { .. }
            ) && w
                .debug_panel
                .inspection
                .rtt
                .log_buffer
                .entries()
                .iter()
                .any(|l| l.text.contains("[PINARA-RTT] seq="))
        })
    });
    wb.read_with(vcx, |w, _| {
        if let RttStatus::Running {
            address,
            channel,
            tcp_port,
            channels_info,
            ..
        } = &w.debug_panel.inspection.rtt.status
        {
            assert_eq!(*address, 0x2000_02f0);
            assert_eq!(*channel, 0);
            eprintln!(
                "[RTT Running] cb=0x{address:08X} ch={channel} tcp={tcp_port} info={}",
                channels_info.trim()
            );
        } else {
            panic!("RTT not running");
        }
    });

    // Send single byte 'A' (0x41) via RTT input box -> verify uplink ack & Live Watch counters while Running!
    vcx.update(|window, cx| {
        let send_in = wb
            .read(cx)
            .debug_panel
            .inspection
            .rtt_send_input
            .clone()
            .unwrap();
        send_in.update(cx, |i, cx| i.set_value("A", window, cx));
        window.focus(&send_in.focus_handle(cx), cx);
    });
    click_in_inspection(vcx, "debug-rtt-send");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            assert_eq!(w.debug_panel.state, Some(DebugState::Running));
            let rtt_acked = w
                .debug_panel
                .inspection
                .rtt
                .log_buffer
                .entries()
                .iter()
                .any(|l| l.text.contains("[PINARA-RTT] ack rx_total=1 last=0x41"));
            let lw = &w.debug_panel.inspection.live_watch;
            let rx_ok = lw.entries[5]
                .last_value
                .as_ref()
                .and_then(|r| r.as_ref().ok())
                .is_some_and(|v| parse_u32_sample(v) == 1);
            let last_ok = lw.entries[6]
                .last_value
                .as_ref()
                .and_then(|r| r.as_ref().ok())
                .is_some_and(|v| parse_u32_sample(v) == 0x41);
            rtt_acked && rx_ok && last_ok
        })
    });
    let mi_during_live_and_rtt = drain_mi_lines(&mut mi_rx);
    assert!(
        mi_during_live_and_rtt.is_empty(),
        "Live Watch & RTT in Running state must issue ZERO GDB MI commands (never halt CPU), got: {mi_during_live_and_rtt:?}"
    );
    wb.read_with(vcx, |w, _| {
        let lines: Vec<String> = w
            .debug_panel
            .inspection
            .rtt
            .log_buffer
            .entries()
            .iter()
            .take(6)
            .map(|e| e.text.clone())
            .collect();
        eprintln!("[RTT Uplink + Ack] {lines:?}");
    });

    click_in_inspection(vcx, "debug-rtt-toggle");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            matches!(w.debug_panel.inspection.rtt.status, RttStatus::Stopped)
        })
    });
    click(vcx, "debug-stop-resume");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.debug_panel.task.is_none())
    });
    assert!(wb.read_with(vcx, |w, _| {
        w.runtime.device_locks().active_leases().is_empty()
    }));

    // Restore repository default `Debug` heartbeat firmware before releasing board
    restore_default_f103_debug_firmware(&wb, vcx);
}
