use std::{cell::Cell, time::Duration};

use gpui_kit::base::input::CursorBlink;
use gpui_kit::component::{Theme, input::Editor};
use gpui_kit::{
    AppContext as _, Context, InteractiveElement as _, ParentElement as _, Render, Styled as _,
    TestAppContext, VisualTestContext, div, point, px, relative,
};

use super::*;

struct Harness {
    editor: Entity<EditorState>,
    scroll: Rc<RefCell<ScrollState>>,
    enabled: bool,
    mounted: bool,
    bubbled: Rc<Cell<usize>>,
}

impl Render for Harness {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui_kit::IntoElement {
        let parent = div().size_full().on_scroll({
            let bubbled = self.bubbled.clone();
            move |_, _, _| bubbled.set(bubbled.get() + 1)
        });
        if !self.mounted {
            return parent.into_any_element();
        }
        parent
            .child(wrap(
                Editor::new(&self.editor)
                    .readonly(true)
                    .bordered(false)
                    .p_0()
                    .h(relative(1.))
                    .into_any_element(),
                &self.editor,
                self.scroll.clone(),
                self.enabled,
                cx,
            ))
            .into_any_element()
    }
}

fn mount(cx: &mut TestAppContext, lines: usize) -> (Entity<Harness>, &mut VisualTestContext) {
    cx.background_executor.allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        gpui_kit::base::set_reduce_motion_preference(
            gpui_kit::base::ReduceMotionPreference::Allow,
            cx,
        );
        Theme::update(cx, |theme| {
            theme.mono_font_family = ".SystemUIFont".into();
            theme.cursor_blink = CursorBlink::steady();
        });
    });
    let (view, cx) = cx.add_window_view(|window, cx| {
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("text")
                .soft_wrap(false)
                .default_value("中文 GPIO\n".repeat(lines))
        });
        Harness {
            editor,
            scroll: Rc::default(),
            enabled: true,
            mounted: true,
            bubbled: Rc::default(),
        }
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
    (view, cx)
}

fn wheel(view: &Entity<Harness>, cx: &mut VisualTestContext, delta: ScrollDelta) {
    let position = view.read_with(cx, |view, cx| view.editor.read(cx).input_bounds().center());
    cx.simulate_event(ScrollEvent {
        position,
        delta,
        ..Default::default()
    });
}

fn frame(cx: &mut VisualTestContext, elapsed: u64) {
    cx.executor().advance_clock(Duration::from_millis(elapsed));
    cx.update(|window, cx| {
        window.simulate_next_frame(cx);
        window.draw(cx).clear(cx);
    });
}

fn offset(view: &Entity<Harness>, cx: &VisualTestContext) -> f64 {
    view.read_with(cx, |view, cx| view.editor.read(cx).scroll_y_f64())
}

fn active(view: &Entity<Harness>, cx: &VisualTestContext) -> bool {
    view.read_with(cx, |view, _| view.scroll.borrow().animation.is_some())
}

#[gpui_kit::test]
fn wheel_moves_the_real_viewport_in_frames_without_changing_text_or_selection(
    cx: &mut TestAppContext,
) {
    let (view, cx) = mount(cx, 200);
    let editor = view.read_with(cx, |view, _| view.editor.clone());
    cx.update(|window, cx| {
        editor.update(cx, |state, cx| state.set_selected_range(0..6, cx));
        window.draw(cx).clear(cx);
    });
    wheel(&view, cx, ScrollDelta::Lines(point(0., -3.)));
    assert!(active(&view, cx));
    assert_eq!(offset(&view, cx), 0.);
    frame(cx, 40);
    let halfway = offset(&view, cx);
    assert!(halfway < 0.);
    frame(cx, 160);
    assert!(offset(&view, cx) < halfway);
    assert!(!active(&view, cx));
    editor.read_with(cx, |state, _| {
        assert_eq!(state.selected_range(), 0..6);
        assert_eq!(state.text().to_string(), "中文 GPIO\n".repeat(200));
        assert!(state.presentation().is_readonly());
    });
}

#[gpui_kit::test]
fn precise_scroll_cancels_animation_and_keeps_the_native_pixel_delta(cx: &mut TestAppContext) {
    let (view, cx) = mount(cx, 200);
    wheel(&view, cx, ScrollDelta::Lines(point(0., -3.)));
    frame(cx, 40);
    let before = offset(&view, cx);
    wheel(&view, cx, ScrollDelta::Pixels(point(px(0.), px(-17.))));
    assert!(!active(&view, cx));
    assert!((offset(&view, cx) - before + 17.).abs() < 0.001);
    let after = offset(&view, cx);
    frame(cx, 200);
    assert_eq!(offset(&view, cx), after);
}

#[gpui_kit::test]
fn successive_wheels_accumulate_and_reversal_cancels_the_old_direction(cx: &mut TestAppContext) {
    let (view, cx) = mount(cx, 200);
    wheel(&view, cx, ScrollDelta::Lines(point(0., -3.)));
    let first = view.read_with(cx, |view, _| {
        view.scroll.borrow().animation.as_ref().unwrap().target
    });
    frame(cx, 30);
    wheel(&view, cx, ScrollDelta::Lines(point(0., -3.)));
    let second = view.read_with(cx, |view, _| {
        view.scroll.borrow().animation.as_ref().unwrap().target
    });
    assert!(second < first);
    frame(cx, 30);
    let before = offset(&view, cx);
    wheel(&view, cx, ScrollDelta::Lines(point(0., 1.)));
    frame(cx, 160);
    assert!(offset(&view, cx) > before);
}

#[gpui_kit::test]
fn explicit_navigation_and_selection_changes_cancel_pending_movement(cx: &mut TestAppContext) {
    let (view, cx) = mount(cx, 200);
    let editor = view.read_with(cx, |view, _| view.editor.clone());
    wheel(&view, cx, ScrollDelta::Lines(point(0., -3.)));
    frame(cx, 30);
    cx.update(|_, cx| editor.update(cx, |state, cx| state.set_scroll_y_f64(-300., cx)));
    frame(cx, 30);
    assert!(!active(&view, cx));
    assert!((offset(&view, cx) + 300.).abs() < 0.001);
    frame(cx, 200);
    assert!((offset(&view, cx) + 300.).abs() < 0.001);
    wheel(&view, cx, ScrollDelta::Lines(point(0., -3.)));
    cx.update(|_, cx| editor.update(cx, |state, cx| state.set_selected_range(0..6, cx)));
    frame(cx, 30);
    assert!(!active(&view, cx));
    editor.read_with(cx, |state, _| assert_eq!(state.selected_range(), 0..6));
}

#[gpui_kit::test]
fn disabling_reduced_motion_and_unmounting_cancel_without_restarting(cx: &mut TestAppContext) {
    let (view, cx) = mount(cx, 200);
    for change in 0..3 {
        wheel(&view, cx, ScrollDelta::Lines(point(0., -3.)));
        frame(cx, 30);
        cx.update(|_, cx| {
            view.update(cx, |view, cx| {
                match change {
                    0 => view.enabled = false,
                    1 => cx.set_reduce_motion(true),
                    _ => view.mounted = false,
                }
                cx.notify();
            })
        });
        frame(cx, 10);
        let stopped = offset(&view, cx);
        assert!(!active(&view, cx));
        cx.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.enabled = true;
                view.mounted = true;
                cx.set_reduce_motion(false);
                cx.notify();
            })
        });
        frame(cx, 200);
        assert_eq!(offset(&view, cx), stopped);
    }
}

#[gpui_kit::test]
fn short_documents_keep_native_parent_propagation(cx: &mut TestAppContext) {
    let (view, cx) = mount(cx, 1);
    wheel(&view, cx, ScrollDelta::Lines(point(0., -3.)));
    assert_eq!(offset(&view, cx), 0.);
    assert!(!active(&view, cx));
    view.read_with(cx, |view, _| assert_eq!(view.bubbled.get(), 1));
}

#[test]
fn modified_horizontal_precise_and_invalid_scrolls_are_left_native() {
    let mut event = ScrollEvent {
        delta: ScrollDelta::Lines(point(0., -3.)),
        ..Default::default()
    };
    assert!(eligible(&event));
    event.modifiers.control = true;
    assert!(!eligible(&event));
    event.modifiers.control = false;
    event.modifiers.shift = true;
    assert!(!eligible(&event));
    event.modifiers = Modifiers::default();
    for delta in [
        ScrollDelta::Lines(point(1., 0.)),
        ScrollDelta::Lines(point(0., f32::NAN)),
        ScrollDelta::Lines(point(0., f32::INFINITY)),
        ScrollDelta::Lines(point(0., 0.)),
        ScrollDelta::Pixels(point(px(0.), px(-3.))),
    ] {
        event.delta = delta;
        assert!(!eligible(&event));
    }
}
