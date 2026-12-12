use gpui_kit::base::input::{Redo, Undo};
use gpui_kit::{
    Entity, EntityInputHandler as _, Modifiers, TestAppContext, VisualTestContext, point,
};

use super::*;
use crate::app::find::tests::{finish, mount};

fn select(wb: &Entity<PinaraWorkbench>, range: Range<usize>, cx: &mut VisualTestContext) {
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(window.is_window_active());
        wb.update(cx, |wb, cx| {
            wb.settings_ui.config.drag_edit = true;
            let state = wb.active_tab().unwrap().editor.entity();
            state.update(cx, |state, cx| {
                state.focus(window, cx);
                state.set_selected_range(range, cx);
            });
        });
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
}

fn position(wb: &Entity<PinaraWorkbench>, offset: usize, cx: &VisualTestContext) -> Point<Pixels> {
    wb.read_with(cx, |wb, cx| {
        let state = wb.active_tab().unwrap().editor.entity().read(cx);
        let bounds = state.range_to_bounds(&(offset..offset)).unwrap();
        point(bounds.origin.x, bounds.center().y)
    })
}

fn down(cx: &mut VisualTestContext, position: Point<Pixels>, modifiers: Modifiers) {
    cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position,
        modifiers,
        click_count: 1,
        first_mouse: false,
    });
}

fn up(cx: &mut VisualTestContext, position: Point<Pixels>, modifiers: Modifiers) {
    cx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position,
        modifiers,
        click_count: 1,
    });
}

fn drag(cx: &mut VisualTestContext, from: Point<Pixels>, to: Point<Pixels>, copy: bool) {
    let modifiers = Modifiers {
        control: copy,
        ..Modifiers::default()
    };
    down(cx, from, modifiers);
    cx.simulate_event(MouseMoveEvent {
        position: to,
        pressed_button: Some(MouseButton::Left),
        modifiers,
    });
    up(cx, to, modifiers);
    cx.run_until_parked();
}

fn contents(wb: &Entity<PinaraWorkbench>, cx: &VisualTestContext) -> String {
    wb.read_with(cx, |wb, cx| {
        wb.active_tab().unwrap().editor.snapshot_text(cx)
    })
}

#[gpui_kit::test]
fn mouse_move_and_ctrl_copy_are_single_native_undo_steps(cx: &mut TestAppContext) {
    let source = "alpha 🙂\r\nbeta\r\n";
    let (wb, vcx, dir) = mount(source, cx);
    for copy in [false, true] {
        select(&wb, 0..5, vcx);
        let from = position(&wb, 2, vcx);
        let to = position(&wb, source.len(), vcx);
        drag(vcx, from, to, copy);
        assert_eq!(
            contents(&wb, vcx),
            if copy {
                "alpha 🙂\r\nbeta\r\nalpha"
            } else {
                " 🙂\r\nbeta\r\nalpha"
            }
        );
        vcx.update(|window, cx| window.dispatch_action(Box::new(Undo), cx));
        vcx.run_until_parked();
        assert_eq!(contents(&wb, vcx), source);
        vcx.update(|window, cx| window.dispatch_action(Box::new(Redo), cx));
        vcx.run_until_parked();
        assert!(contents(&wb, vcx).ends_with("alpha"));
        vcx.update(|window, cx| window.dispatch_action(Box::new(Undo), cx));
        vcx.run_until_parked();
    }
    finish(wb, vcx, dir);
}

#[gpui_kit::test]
fn click_falls_back_to_native_caret_and_selected_drop_keeps_selection(cx: &mut TestAppContext) {
    let (wb, vcx, dir) = mount("abcdefghij", cx);
    select(&wb, 0..8, vcx);
    let from = position(&wb, 1, vcx);
    let inside = position(&wb, 5, vcx);
    drag(vcx, from, inside, false);
    assert_eq!(contents(&wb, vcx), "abcdefghij");
    assert_eq!(
        wb.read_with(vcx, |wb, cx| wb
            .active_tab()
            .unwrap()
            .editor
            .entity()
            .read(cx)
            .selected_range()),
        0..8
    );
    down(vcx, inside, Modifiers::default());
    up(vcx, inside, Modifiers::default());
    vcx.run_until_parked();
    assert_eq!(
        wb.read_with(vcx, |wb, cx| wb
            .active_tab()
            .unwrap()
            .editor
            .entity()
            .read(cx)
            .selected_range()),
        5..5
    );
    finish(wb, vcx, dir);
}

#[gpui_kit::test]
fn native_selection_alt_and_right_click_are_not_intercepted(cx: &mut TestAppContext) {
    let (wb, vcx, dir) = mount("abcdefghij\nsecond", cx);
    select(&wb, 0..0, vcx);
    let from = position(&wb, 1, vcx);
    let to = position(&wb, 5, vcx);
    drag(vcx, from, to, false);
    assert_eq!(
        wb.read_with(vcx, |wb, cx| wb
            .active_tab()
            .unwrap()
            .editor
            .entity()
            .read(cx)
            .selected_range()),
        1..5
    );
    for modifiers in [
        Modifiers {
            alt: true,
            ..Modifiers::default()
        },
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    ] {
        select(&wb, 0..8, vcx);
        down(vcx, from, modifiers);
        assert!(wb.read_with(vcx, |wb, _| wb.drag_edit.gesture.is_none()));
        up(vcx, from, modifiers);
    }
    select(&wb, 0..8, vcx);
    vcx.simulate_event(MouseDownEvent {
        button: MouseButton::Right,
        position: from,
        click_count: 1,
        ..Default::default()
    });
    assert!(wb.read_with(vcx, |wb, _| wb.drag_edit.gesture.is_none()));
    assert_eq!(contents(&wb, vcx), "abcdefghij\nsecond");
    finish(wb, vcx, dir);
}

#[gpui_kit::test]
fn readonly_ime_and_mid_drag_changes_cannot_mutate_text(cx: &mut TestAppContext) {
    let (wb, vcx, dir) = mount("abcdefghij", cx);
    for mode in 0..4 {
        select(&wb, 0..3, vcx);
        let from = position(&wb, 1, vcx);
        let to = position(&wb, 9, vcx);
        if mode == 2 {
            // Rendering derives native read-only from the tab. Test the native guard before repaint.
            vcx.update(|window, cx| {
                wb.update(cx, |wb, cx| {
                    wb.active_tab()
                        .unwrap()
                        .editor
                        .entity()
                        .update(cx, |s, cx| s.set_readonly(true, cx));
                });
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left,
                        position: from,
                        click_count: 1,
                        ..Default::default()
                    }),
                    cx,
                );
                assert!(wb.read(cx).drag_edit.gesture.is_none());
            });
            up(vcx, to, Modifiers::default());
            assert_eq!(contents(&wb, vcx), "abcdefghij");
            continue;
        }
        vcx.update(|window, cx| {
            wb.update(cx, |wb, cx| {
                let tab = wb.active_tab_mut().unwrap();
                match mode {
                    0 => tab.meta.disk_metadata.read_only = true,
                    1 => tab.editor.set_manual_readonly(true, cx),
                    _ => tab.editor.entity().update(cx, |s, cx| {
                        s.replace_and_mark_text_in_range(None, "中", None, window, cx)
                    }),
                }
            })
        });
        let before = contents(&wb, vcx);
        drag(vcx, from, to, false);
        assert_eq!(contents(&wb, vcx), before, "guard mode {mode}");
        vcx.update(|window, cx| {
            wb.update(cx, |wb, cx| {
                let tab = wb.active_tab_mut().unwrap();
                tab.meta.disk_metadata.read_only = false;
                tab.editor.set_manual_readonly(false, cx);
                tab.editor.entity().update(cx, |s, cx| {
                    s.set_readonly(false, cx);
                    if s.is_composing() {
                        s.replace_text_in_range(None, "", window, cx);
                    }
                    s.set_value("abcdefghij", window, cx);
                });
            })
        });
        vcx.run_until_parked();
    }
    select(&wb, 0..3, vcx);
    let from = position(&wb, 1, vcx);
    let to = position(&wb, 9, vcx);
    down(vcx, from, Modifiers::default());
    assert!(wb.read_with(vcx, |wb, _| wb.drag_edit.gesture.is_some()));
    vcx.update(|window, cx| {
        wb.update(cx, |wb, cx| {
            wb.active_tab()
                .unwrap()
                .editor
                .entity()
                .update(cx, |s, cx| s.replace_text_in_range(None, "new", window, cx));
        })
    });
    vcx.run_until_parked();
    let edited = contents(&wb, vcx);
    up(vcx, to, Modifiers::default());
    assert_eq!(contents(&wb, vcx), edited);
    finish(wb, vcx, dir);
}

#[gpui_kit::test]
fn focus_modal_workspace_change_and_scroll_cancel_pending_drag(cx: &mut TestAppContext) {
    let (wb, vcx, dir) = mount("abcdefghij", cx);
    for mode in 0..4 {
        select(&wb, 0..3, vcx);
        let from = position(&wb, 1, vcx);
        let to = position(&wb, 9, vcx);
        down(vcx, from, Modifiers::default());
        assert!(wb.read_with(vcx, |wb, _| wb.drag_edit.gesture.is_some()));
        match mode {
            0 => vcx
                .update(|window, cx| wb.update(cx, |wb, cx| window.focus(&wb.workbench_focus, cx))),
            1 => vcx.update(|_, cx| wb.update(cx, |wb, _| wb.settings_ui.open = true)),
            2 => vcx.update(|_, cx| wb.update(cx, |wb, _| wb.workspace_epoch.0 += 1)),
            _ => vcx.simulate_event(ScrollEvent {
                position: from,
                delta: gpui_kit::ScrollDelta::Lines(point(0., 1.)),
                ..Default::default()
            }),
        }
        vcx.run_until_parked();
        up(vcx, to, Modifiers::default());
        assert_eq!(contents(&wb, vcx), "abcdefghij");
        vcx.update(|_, cx| wb.update(cx, |wb, _| wb.settings_ui.open = false));
    }
    finish(wb, vcx, dir);
}

#[gpui_kit::test]
fn external_files_open_buffers_and_a_single_folder_uses_workspace_trust(cx: &mut TestAppContext) {
    use crate::app::tests::pump_until;
    use gpui_kit::FileDropEvent;
    let (wb, vcx, dir) = mount("", cx);
    let folder = dir.join("dropped-project");
    std::fs::create_dir(&folder).unwrap();
    let a = folder.join("a.txt");
    let b = folder.join("b中.txt");
    std::fs::write(&a, "first\r\n").unwrap();
    std::fs::write(&b, "second🙂\n").unwrap();
    let position = position(&wb, 0, vcx);
    let drop = |vcx: &mut VisualTestContext, paths: Vec<std::path::PathBuf>| {
        vcx.update(|window, cx| {
            window.dispatch_event(
                PlatformInput::FileDrop(FileDropEvent::Entered {
                    position,
                    paths: ExternalPaths(paths.into()),
                }),
                cx,
            );
            window.dispatch_event(
                PlatformInput::FileDrop(FileDropEvent::Submit { position }),
                cx,
            );
        });
    };
    drop(vcx, vec![a.clone(), b.clone()]);
    pump_until(vcx, 200, |cx| {
        wb.read_with(cx, |wb, _| {
            wb.tabs.values().any(|t| t.meta.path == a) && wb.tabs.values().any(|t| t.meta.path == b)
        })
    });
    wb.read_with(vcx, |wb, cx| {
        assert_eq!(
            wb.tabs
                .values()
                .find(|t| t.meta.path == b)
                .unwrap()
                .editor
                .snapshot_text(cx),
            "second🙂\n"
        );
        assert!(wb.workspace.is_none());
    });
    drop(vcx, vec![folder.clone()]);
    pump_until(vcx, 200, |cx| {
        wb.read_with(cx, |wb, _| wb.workspace_trust_modal.is_some())
    });
    wb.read_with(vcx, |wb, _| {
        let actual = &wb.workspace.as_ref().unwrap().root_path;
        assert_eq!(
            std::fs::canonicalize(actual).unwrap(),
            std::fs::canonicalize(&folder).unwrap()
        );
        assert!(wb.workspace_trust_modal.is_some());
    });
    assert_eq!(std::fs::read_to_string(a).unwrap(), "first\r\n");
    assert_eq!(std::fs::read_to_string(b).unwrap(), "second🙂\n");
    finish(wb, vcx, dir);
}

#[gpui_kit::test]
fn external_drop_cancelled_before_dispatch_never_opens_a_file(cx: &mut TestAppContext) {
    let (wb, vcx, dir) = mount("", cx);
    let file = dir.join("not-opened.txt");
    std::fs::write(&file, "keep").unwrap();
    let tabs = wb.read_with(vcx, |wb, _| wb.tabs.len());
    vcx.update(|window, cx| {
        wb.update(cx, |wb, cx| {
            wb.on_external_paths(&ExternalPaths(vec![file.clone()].into()), window, cx);
            wb.workspace_epoch.0 += 1;
            wb.drag_edit.cancel();
        })
    });
    for _ in 0..10 {
        vcx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(wb.read_with(vcx, |wb, _| wb.tabs.len()), tabs);
    assert!(wb.read_with(vcx, |wb, _| wb.pending_opens.is_empty()));
    assert_eq!(std::fs::read_to_string(file).unwrap(), "keep");
    finish(wb, vcx, dir);
}
