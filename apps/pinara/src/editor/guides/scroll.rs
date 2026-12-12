//! Wheel smoothing layered over the native editor's event handling and scroll limits.

use std::{
    cell::RefCell,
    ops::Range,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

use gpui_kit::component::input::EditorState;
use gpui_kit::{
    AnyElement, App, Bounds, Element, ElementId, Entity, FocusHandle, GlobalElementId,
    InspectorElementId, IntoElement as _, KeyDownEvent, LayoutId, Modifiers, MouseDownEvent,
    MouseExitEvent, MouseMoveEvent, MouseUpEvent, Pixels, ScrollDelta, ScrollEvent, Window,
};

const DURATION: Duration = Duration::from_millis(130);

#[derive(Default)]
pub(super) struct ScrollState {
    animation: Option<Animation>,
    generation: u64,
    dragging: bool,
}

impl ScrollState {
    fn cancel(&mut self) {
        self.animation = None;
        self.generation = self.generation.wrapping_add(1);
    }
}

struct Animation {
    from: f64,
    target: f64,
    last: f64,
    started: Instant,
    activity: Activity,
}

#[derive(PartialEq)]
struct Activity {
    selections: Vec<(Range<usize>, bool)>,
    version: usize,
    focus: Option<FocusHandle>,
    bounds: Bounds<Pixels>,
    line_height: Option<Pixels>,
    height: f64,
}

impl Activity {
    fn read(state: &EditorState, window: &Window, cx: &App) -> Self {
        Self {
            selections: state.selections(),
            version: state.display_map().version(),
            focus: window.focused(cx),
            bounds: state.input_bounds(),
            line_height: state.line_height(),
            height: state.content_height_f64(),
        }
    }
}

/// Pass `smooth_scroll && animations` as `enabled`; reduced motion is checked here.
pub(super) fn wrap(
    editor: AnyElement,
    state: &Entity<EditorState>,
    scroll: Rc<RefCell<ScrollState>>,
    enabled: bool,
    cx: &App,
) -> AnyElement {
    if !enabled || cx.reduce_motion() {
        scroll.borrow_mut().cancel();
        return editor;
    }
    SmoothEditor {
        editor,
        state: state.clone(),
        scroll,
    }
    .into_any_element()
}

struct SmoothEditor {
    editor: AnyElement,
    state: Entity<EditorState>,
    scroll: Rc<RefCell<ScrollState>>,
}

// Element state is discarded when this editor is unmounted, even if its tab stays alive.
struct MountGuard(Weak<RefCell<ScrollState>>);

impl Drop for MountGuard {
    fn drop(&mut self) {
        if let Some(scroll) = self.0.upgrade() {
            let mut scroll = scroll.borrow_mut();
            scroll.cancel();
            scroll.dragging = false;
        }
    }
}

impl SmoothEditor {
    fn advance(&self, window: &mut Window, cx: &mut App) {
        let mut scroll = self.scroll.borrow_mut();
        let dragging = scroll.dragging;
        let Some(animation) = &mut scroll.animation else {
            return;
        };
        let state = self.state.read(cx);
        if cx.reduce_motion()
            || !window.is_window_active()
            || dragging
            || cx.has_active_drag()
            || state.is_composing()
            || window.modifiers() != Modifiers::default()
            || animation.activity != Activity::read(state, window, cx)
            || (animation.last - state.scroll_y_f64()).abs() > 0.001
        {
            scroll.cancel();
            return;
        }
        let progress = (cx
            .background_executor()
            .now()
            .saturating_duration_since(animation.started)
            .as_secs_f64()
            / DURATION.as_secs_f64())
        .min(1.);
        let next =
            animation.from + (animation.target - animation.from) * (1. - (1. - progress).powi(3));
        let delta = next - state.scroll_y_f64();
        animation.last = next;
        if progress >= 1. {
            scroll.animation = None;
        }
        drop(scroll);
        // The immediate API leaves pending native cursor-reveal and explicit scroll requests intact.
        self.state
            .update(cx, |state, cx| state.scroll_by_y_f64(delta, cx));
    }

    fn observe_wheel(&self, window: &mut Window) {
        let editor = self.state.downgrade();
        let shared = self.scroll.clone();
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if !phase.capture() {
                return;
            }
            let Some(editor) = editor.upgrade() else {
                return;
            };
            let state = editor.read(cx);
            if !eligible(event)
                || !state.input_bounds().contains(&event.position)
                || shared.borrow().dragging
                || state.is_composing()
                || cx.reduce_motion()
                || cx.has_active_drag()
            {
                shared.borrow_mut().cancel();
                return;
            }
            let before = state.scroll_y_f64();
            let activity = Activity::read(state, window, cx);
            let generation = {
                let mut scroll = shared.borrow_mut();
                scroll.generation = scroll.generation.wrapping_add(1);
                scroll.generation
            };
            let shared = Rc::downgrade(&shared);
            let editor = editor.downgrade();
            // Observe the result after native handlers decide which control consumes this event.
            window.defer(cx, move |window, cx| {
                let (Some(shared), Some(editor)) = (shared.upgrade(), editor.upgrade()) else {
                    return;
                };
                let mut scroll = shared.borrow_mut();
                if scroll.generation != generation {
                    return;
                }
                let state = editor.read(cx);
                let after = state.scroll_y_f64();
                let delta = after - before;
                if !delta.is_finite()
                    || delta == 0.
                    || cx.reduce_motion()
                    || activity != Activity::read(state, window, cx)
                {
                    scroll.cancel();
                    return;
                }
                let previous = scroll.animation.as_ref().filter(|animation| {
                    animation.activity == activity
                        && (animation.last - before).abs() <= 0.001
                        && (animation.target - before).signum() == delta.signum()
                });
                let base = previous.map_or(before, |animation| animation.target);
                let minimum = (f64::from(f32::from(state.input_bounds().size.height))
                    - state.content_height_f64())
                .min(0.);
                let target = (base + delta).clamp(minimum, 0.);
                scroll.animation = Some(Animation {
                    from: before,
                    target,
                    last: before,
                    started: cx.background_executor().now(),
                    activity,
                });
                drop(scroll);
                editor.update(cx, |state, cx| state.scroll_by_y_f64(before - after, cx));
            });
        });
    }

    fn observe_cancellation(&self, window: &mut Window) {
        let shared = self.scroll.clone();
        window.on_mouse_event(move |_: &MouseDownEvent, phase, _, _| {
            if phase.capture() {
                let mut scroll = shared.borrow_mut();
                scroll.cancel();
                scroll.dragging = true;
            }
        });
        let shared = self.scroll.clone();
        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, _| {
            if phase.capture() {
                shared.borrow_mut().dragging = false;
            }
        });
        let shared = self.scroll.clone();
        let editor = self.state.downgrade();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
            if !phase.capture() {
                return;
            }
            let mut scroll = shared.borrow_mut();
            scroll.dragging = event.pressed_button.is_some();
            if scroll.dragging
                || editor
                    .upgrade()
                    .is_none_or(|editor| !editor.read(cx).input_bounds().contains(&event.position))
            {
                scroll.cancel();
            }
        });
        let shared = self.scroll.clone();
        window.on_mouse_event(move |_: &MouseExitEvent, phase, _, _| {
            if phase.capture() {
                shared.borrow_mut().cancel();
            }
        });
        let shared = self.scroll.clone();
        window.on_key_event(move |_: &KeyDownEvent, phase, _, _| {
            if phase.capture() {
                shared.borrow_mut().cancel();
            }
        });
    }
}

fn eligible(event: &ScrollEvent) -> bool {
    matches!(event.delta, ScrollDelta::Lines(delta)
        if delta.y.is_finite() && delta.y != 0. && delta.x == 0.)
        && event.modifiers == Modifiers::default()
}

impl Element for SmoothEditor {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(("pinara-smooth-scroll", self.state.entity_id()).into())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.editor.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_element_state(
            id.expect("smooth editor has an element id"),
            |guard: Option<MountGuard>, window| {
                let guard = guard.unwrap_or_else(|| {
                    self.scroll.borrow_mut().cancel();
                    MountGuard(Rc::downgrade(&self.scroll))
                });
                self.advance(window, cx);
                self.editor.prepaint(window, cx);
                let state = self.state.read(cx);
                let mut scroll = self.scroll.borrow_mut();
                if scroll.animation.as_ref().is_some_and(|animation| {
                    animation.activity != Activity::read(state, window, cx)
                        || (animation.last - state.scroll_y_f64()).abs() > 0.001
                }) {
                    scroll.cancel();
                }
                if scroll.animation.is_some() {
                    window.request_animation_frame();
                }
                ((), guard)
            },
        );
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.observe_wheel(window);
        self.observe_cancellation(window);
        self.editor.paint(window, cx);
    }
}

#[cfg(test)]
#[path = "scroll/tests.rs"]
mod tests;
