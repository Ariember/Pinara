//! Reusable horizontal-scrolling container for wide Markdown blocks
//! (display math equations, Mermaid diagrams, wide tables, and code blocks).
//!
//! Design goals:
//! - Content narrower than the container renders naturally (centered when `center_when_fits` is
//!   enabled, full-width otherwise) with **no** scrollbar chrome.
//! - Content wider than the container stays intact on one horizontal track (never wrapped or
//!   split vertically and never left-clipped by `justify_center()`), starting cleanly at the left
//!   edge so 100% of the content is reachable via horizontal scrolling.
//! - Provides a sleek pill-shaped bottom [`Scrollbar`] whenever content overflows horizontally,
//!   along with smooth Windows Precision Touchpad / trackpad two-finger horizontal swiping,
//!   horizontal mouse wheel (`WM_MOUSEHWHEEL`), and `Shift + Wheel` support.
//! - Leaves plain vertical mouse-wheel and vertical touchpad scrolling untouched so scrolling
//!   down a long Markdown note is never trapped when the cursor passes over a wide block.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::{
    AnyElement, App, Axis, Bounds, ContentMask, Element, ElementId, GlobalElementId, Hitbox,
    HitboxBehavior, Hsla, InspectorElementId, InteractiveElement as _, IntoElement, LayoutId,
    MouseButton, MouseDownEvent, ParentElement as _, Pixels, Point, Position, RenderOnce,
    ScrollEvent, ScrollHandle, StatefulInteractiveElement as _, Style, Styled as _, TouchPhase,
    ViewElement, Window, div, px, relative, transparent_black,
};

/// Callback invoked on left mouse-down inside the scrollable content area (not on the scrollbar).
pub type HScrollMouseDownCallback =
    std::rc::Rc<dyn Fn(Point<Pixels>, &mut Window, &mut App) + 'static>;

/// Callback invoked on left click inside the scrollable content area (not on the scrollbar).
pub type HScrollClickCallback = std::rc::Rc<dyn Fn(&mut Window, &mut App) + 'static>;

/// Visual theme tokens for [`HorizontalScrollBox`]'s bottom pill scrollbar.
#[derive(Debug, Clone, Copy)]
pub struct HScrollBarColors {
    pub thumb: Hsla,
    pub thumb_hover: Hsla,
    pub thumb_active: Hsla,
    pub track_hover: Hsla,
}

impl HScrollBarColors {
    pub fn for_dark(is_dark: bool) -> Self {
        if is_dark {
            Self {
                thumb: gpui_kit::rgba(0x94A3B858).into(),
                thumb_hover: gpui_kit::rgba(0x94A3B890).into(),
                thumb_active: gpui_kit::rgba(0xCBD5E1B8).into(),
                track_hover: gpui_kit::rgba(0xFFFFFF0D).into(),
            }
        } else {
            Self {
                thumb: gpui_kit::rgba(0x64748B44).into(),
                thumb_hover: gpui_kit::rgba(0x64748B78).into(),
                thumb_active: gpui_kit::rgba(0x475569A8).into(),
                track_hover: gpui_kit::rgba(0x0F172A0A).into(),
            }
        }
    }
}

/// Reusable horizontal-scrolling block container with an automatic bottom pill scrollbar.
pub struct HorizontalScrollBox {
    id: ElementId,
    child: AnyElement,
    center_when_fits: bool,
    pad_x: Pixels,
    pad_top: Pixels,
    pad_bottom: Pixels,
    margin_y: Pixels,
    radius: Pixels,
    bg: Option<Hsla>,
    hover_bg: Option<Hsla>,
    border_color: Option<Hsla>,
    cursor_text: bool,
    cursor_pointer: bool,
    scrollbar_colors: HScrollBarColors,
    on_mouse_down: Option<HScrollMouseDownCallback>,
    on_click: Option<HScrollClickCallback>,
}

impl HorizontalScrollBox {
    pub fn new(id: impl Into<ElementId>, child: impl IntoElement, is_dark: bool) -> Self {
        Self {
            id: id.into(),
            child: child.into_any_element(),
            center_when_fits: false,
            pad_x: px(0.0),
            pad_top: px(0.0),
            pad_bottom: px(0.0),
            margin_y: px(0.0),
            radius: px(0.0),
            bg: None,
            hover_bg: None,
            border_color: None,
            cursor_text: false,
            cursor_pointer: false,
            scrollbar_colors: HScrollBarColors::for_dark(is_dark),
            on_mouse_down: None,
            on_click: None,
        }
    }

    /// Centers the child horizontally when it fits within the viewport, and pins it to the left
    /// edge (zero left-clipping) when it overflows and becomes horizontally scrollable.
    pub fn center_when_fits(mut self, center: bool) -> Self {
        self.center_when_fits = center;
        self
    }

    pub fn pad_x(mut self, pad: Pixels) -> Self {
        self.pad_x = pad;
        self
    }

    pub fn pad_top(mut self, pad: Pixels) -> Self {
        self.pad_top = pad;
        self
    }

    pub fn pad_bottom(mut self, pad: Pixels) -> Self {
        self.pad_bottom = pad;
        self
    }

    pub fn my(mut self, margin: Pixels) -> Self {
        self.margin_y = margin;
        self
    }

    pub fn rounded(mut self, radius: Pixels) -> Self {
        self.radius = radius;
        self
    }

    pub fn bg(mut self, color: Hsla) -> Self {
        self.bg = Some(color);
        self
    }

    pub fn hover_bg(mut self, color: Hsla) -> Self {
        self.hover_bg = Some(color);
        self
    }

    pub fn border_color(mut self, color: Hsla) -> Self {
        self.border_color = Some(color);
        self
    }

    pub fn cursor_text(mut self) -> Self {
        self.cursor_text = true;
        self
    }

    pub fn cursor_pointer(mut self) -> Self {
        self.cursor_pointer = true;
        self
    }

    pub fn on_mouse_down(mut self, cb: HScrollMouseDownCallback) -> Self {
        self.on_mouse_down = Some(cb);
        self
    }

    pub fn on_click(mut self, cb: HScrollClickCallback) -> Self {
        self.on_click = Some(cb);
        self
    }
}

impl RenderOnce for HorizontalScrollBox {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state_id: ElementId = (self.id.clone(), "hscroll-handle").into();
        let scroll_handle = window
            .use_keyed_state(state_id, cx, |_, _| ScrollHandle::new())
            .read(cx)
            .clone();

        let inner = if self.center_when_fits {
            // Safe horizontal centering:
            // - When child + horizontal padding fits inside the viewport, `min_w_full()` expands
            //   the row to viewport width and the two equal `flex_1` spacers center the child.
            // - When child overflows, `flex_none()` lets the row grow to the full natural width of
            //   the child while both spacers collapse to 0px, keeping x = 0 cleanly at the left
            //   edge with zero negative-x clipping.
            div()
                .flex()
                .flex_row()
                .flex_none()
                .min_w_full()
                .items_center()
                .px(self.pad_x)
                .pt(self.pad_top)
                .pb(self.pad_bottom)
                .child(div().flex_1().min_w_0())
                .child(div().flex_shrink_0().child(self.child))
                .child(div().flex_1().min_w_0())
        } else {
            div()
                .flex()
                .flex_col()
                .flex_none()
                .min_w_full()
                .px(self.pad_x)
                .pt(self.pad_top)
                .pb(self.pad_bottom)
                .child(self.child)
        };

        let viewport_id: ElementId = (self.id.clone(), "hscroll-viewport").into();
        let viewport = div()
            .id(viewport_id)
            .w_full()
            .flex()
            .flex_row()
            .overflow_hidden()
            .track_scroll(&scroll_handle)
            .child(inner);

        let bar_colors = self.scrollbar_colors;
        let scrollbar_id: ElementId = (self.id.clone(), "hscroll-bar").into();
        let scrollbar = Scrollbar::horizontal(&scroll_handle)
            .id(scrollbar_id)
            .mode(ScrollbarMode::Always)
            .viewport_from_layout()
            .styles(move |styles| {
                styles
                    .track(|s| s.bg(transparent_black()).width(px(12.0)))
                    .track_hover(|s| s.bg(bar_colors.track_hover).width(px(12.0)))
                    .track_active(|s| s.bg(bar_colors.track_hover).width(px(12.0)))
                    .thumb(|s| {
                        s.bg(bar_colors.thumb)
                            .width(px(5.0))
                            .inset(px(3.0))
                            .radius(px(999.0))
                            .min_length(px(36.0))
                    })
                    .thumb_hover(|s| {
                        s.bg(bar_colors.thumb_hover)
                            .width(px(6.5))
                            .inset(px(2.5))
                            .radius(px(999.0))
                            .min_length(px(36.0))
                    })
                    .thumb_active(|s| {
                        s.bg(bar_colors.thumb_active)
                            .width(px(7.0))
                            .inset(px(2.5))
                            .radius(px(999.0))
                            .min_length(px(36.0))
                    })
            });

        let scroll_overlay_id: ElementId = (self.id.clone(), "hscroll-wheel-overlay").into();

        let mut outer = div()
            .id(self.id)
            .relative()
            .w_full()
            .min_w_0()
            .overflow_hidden();

        if self.margin_y > px(0.0) {
            outer = outer.my(self.margin_y);
        }
        if self.radius > px(0.0) {
            outer = outer.rounded(self.radius);
        }
        if let Some(bg) = self.bg {
            outer = outer.bg(bg);
        }
        if let Some(border) = self.border_color {
            outer = outer.border_1().border_color(border);
        }
        if let Some(hover_bg) = self.hover_bg {
            outer = outer.hover(move |s| s.bg(hover_bg));
        }
        if self.cursor_text {
            outer = outer.cursor_text();
        } else if self.cursor_pointer {
            outer = outer.cursor_pointer();
        }

        if let Some(cb) = self.on_mouse_down {
            outer = outer.on_mouse_down(
                MouseButton::Left,
                move |event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    cb(event.position, window, cx);
                },
            );
        } else if let Some(click_cb) = self.on_click {
            outer = outer
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    click_cb(window, cx);
                });
        }

        outer
            .child(viewport)
            .child(HorizontalScrollOverlay {
                id: scroll_overlay_id,
                scroll_handle: scroll_handle.clone(),
            })
            .child(div().absolute().inset_0().child(scrollbar))
    }
}

impl IntoElement for HorizontalScrollBox {
    type Element = ViewElement<Self>;

    fn into_element(self) -> Self::Element {
        ViewElement::new(self)
    }
}

/// Gap between precise touchpad scroll events after which a new gesture begins even if the
/// platform did not deliver `TouchPhase::Ended` / `TouchPhase::Started`.
const GESTURE_RESET_GAP: Duration = Duration::from_millis(80);
/// Single-frame magnitude (px) above which an unambiguous directional motion locks immediately.
const IMMEDIATE_LOCK_THRESHOLD: f32 = 2.0;
/// Cumulative displacement (px) required to lock an axis when per-frame deltas are small
/// (common on 60–144 Hz Windows Precision Touchpads).
const ACCUM_LOCK_THRESHOLD: f32 = 3.5;
/// Directional dominance ratio required when locking an axis with motion on both axes.
const LOCK_DOMINANCE_RATIO: f32 = 1.15;
/// Cumulative horizontal travel (px) required to pivot from a Vertical lock to Horizontal
/// during a continuous gesture without lifting fingers.
const UNLOCK_TO_HORIZONTAL_TRAVEL: f32 = 3.5;
/// Cumulative vertical travel (px) required to pivot from a Horizontal lock back to Vertical
/// (higher hysteresis so natural diagonal wobble during a horizontal swipe never jitters the page).
const UNLOCK_TO_VERTICAL_TRAVEL: f32 = 10.0;
/// Minimum horizontal overflow (px) required before intercepting horizontal scroll gestures.
const MIN_HORIZONTAL_OVERFLOW: f32 = 0.5;

/// Outcome of classifying one incoming scroll event for a [`HorizontalScrollBox`].
#[derive(Debug, Clone, Copy, PartialEq)]
enum HorizontalScrollDecision {
    /// Apply this horizontal pixel delta (clamped to `[ -max_x, 0 ]`) and stop propagation.
    ScrollHorizontal(f32),
    /// Consume the event (stop propagation) without changing scroll offset, preventing horizontal
    /// wobble or edge inertia from leaking into an ancestor scroller.
    ConsumeNoOp,
    /// Leave the event untouched so the parent vertical document scroller handles it.
    PassThrough,
}

/// Per-box touchpad gesture axis classifier tailored for Windows DirectManipulation and
/// macOS/Linux precision trackpads.
///
/// Unlike GPUI's default `OngoingScroll` (which locks on the very first sub-pixel sample and
/// requires a single `>= 6px` frame to unlock, causing smooth 1–5 px/frame Windows touchpad
/// horizontal swipes to get stuck in Vertical mode), this state machine accumulates small
/// per-frame deltas before locking and unlocks cleanly on sustained or pure horizontal motion.
#[derive(Debug, Clone, Copy, Default)]
struct HorizontalGestureLock {
    locked_axis: Option<Axis>,
    accum_x: f32,
    accum_y: f32,
    switch_travel: f32,
    last_event: Option<Instant>,
}

/// Inputs to [`HorizontalGestureLock::classify`] for a single incoming scroll event.
#[derive(Debug, Clone, Copy)]
struct ScrollSample {
    delta_x: f32,
    delta_y: f32,
    is_precise: bool,
    touch_phase: TouchPhase,
    shift_held: bool,
    has_horizontal_overflow: bool,
    now: Instant,
}

impl HorizontalGestureLock {
    fn reset_gesture(&mut self) {
        self.locked_axis = None;
        self.accum_x = 0.0;
        self.accum_y = 0.0;
        self.switch_travel = 0.0;
    }

    fn classify(&mut self, sample: ScrollSample) -> HorizontalScrollDecision {
        let ScrollSample {
            delta_x,
            delta_y,
            is_precise,
            touch_phase,
            shift_held,
            has_horizontal_overflow,
            now,
        } = sample;
        if !delta_x.is_finite() || !delta_y.is_finite() {
            return HorizontalScrollDecision::PassThrough;
        }

        if matches!(touch_phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            self.reset_gesture();
            self.last_event = None;
            return HorizontalScrollDecision::PassThrough;
        }

        if !has_horizontal_overflow {
            return HorizontalScrollDecision::PassThrough;
        }

        let ax = delta_x.abs();
        let ay = delta_y.abs();

        // Explicit Shift + Scroll always scrolls horizontally (Windows maps Shift+Wheel to
        // `delta.x`, while macOS/Linux keep it on `delta.y`).
        if shift_held {
            if ax > 0.0 {
                return HorizontalScrollDecision::ScrollHorizontal(delta_x);
            }
            if ay > 0.0 {
                return HorizontalScrollDecision::ScrollHorizontal(delta_y);
            }
            return HorizontalScrollDecision::PassThrough;
        }

        // Non-precise line wheel (e.g. `WM_MOUSEHWHEEL`, tilt wheels, legacy touchpad drivers).
        if !is_precise {
            if ax > 0.0 && ax >= ay {
                return HorizontalScrollDecision::ScrollHorizontal(delta_x);
            }
            return HorizontalScrollDecision::PassThrough;
        }

        // Precise touchpad / trackpad pixel stream.
        if ax == 0.0 && ay == 0.0 {
            if touch_phase == TouchPhase::Started {
                self.reset_gesture();
                self.last_event = None;
            }
            return HorizontalScrollDecision::PassThrough;
        }

        let starts_new = touch_phase == TouchPhase::Started
            || self
                .last_event
                .is_none_or(|last| now.saturating_duration_since(last) >= GESTURE_RESET_GAP);
        if starts_new {
            self.reset_gesture();
        }
        self.last_event = Some(now);

        match self.locked_axis {
            Some(Axis::Horizontal) => {
                if ay > ax * 1.8 && ay > 0.5 {
                    self.switch_travel += ay;
                    if self.switch_travel >= UNLOCK_TO_VERTICAL_TRAVEL {
                        self.locked_axis = Some(Axis::Vertical);
                        self.switch_travel = 0.0;
                        return HorizontalScrollDecision::PassThrough;
                    }
                    return if ax > 0.0 {
                        HorizontalScrollDecision::ScrollHorizontal(delta_x)
                    } else {
                        HorizontalScrollDecision::ConsumeNoOp
                    };
                }
                self.switch_travel = 0.0;
                if ax > 0.0 {
                    HorizontalScrollDecision::ScrollHorizontal(delta_x)
                } else {
                    HorizontalScrollDecision::ConsumeNoOp
                }
            }
            Some(Axis::Vertical) => {
                // Windows DirectManipulation with RAILS_X emits pure horizontal frames (`ay == 0`).
                if ay == 0.0 && ax >= 0.5 {
                    self.locked_axis = Some(Axis::Horizontal);
                    self.switch_travel = 0.0;
                    return HorizontalScrollDecision::ScrollHorizontal(delta_x);
                }
                if ax > ay * 1.4 && ax > 0.25 {
                    self.switch_travel += ax;
                    if self.switch_travel >= UNLOCK_TO_HORIZONTAL_TRAVEL {
                        self.locked_axis = Some(Axis::Horizontal);
                        self.switch_travel = 0.0;
                        return HorizontalScrollDecision::ScrollHorizontal(delta_x);
                    }
                } else {
                    self.switch_travel = 0.0;
                }
                HorizontalScrollDecision::PassThrough
            }
            None => {
                self.accum_x += ax;
                self.accum_y += ay;

                // Pure horizontal motion (e.g. DirectManipulation horizontal rail) locks promptly.
                if ay == 0.0 && ax > 0.0 {
                    if self.accum_x >= 1.0 || self.accum_x > self.accum_y * LOCK_DOMINANCE_RATIO {
                        self.locked_axis = Some(Axis::Horizontal);
                    }
                    return HorizontalScrollDecision::ScrollHorizontal(delta_x);
                }

                // Clear single-frame directional intent locks immediately with zero lag.
                if ax >= IMMEDIATE_LOCK_THRESHOLD && ax > ay * LOCK_DOMINANCE_RATIO {
                    self.locked_axis = Some(Axis::Horizontal);
                    return HorizontalScrollDecision::ScrollHorizontal(delta_x);
                }
                if ay >= IMMEDIATE_LOCK_THRESHOLD && ay > ax * LOCK_DOMINANCE_RATIO {
                    self.locked_axis = Some(Axis::Vertical);
                    return HorizontalScrollDecision::PassThrough;
                }

                // Small high-frequency frames accumulate before committing to an axis.
                if self.accum_x.max(self.accum_y) >= ACCUM_LOCK_THRESHOLD {
                    if self.accum_x > self.accum_y {
                        self.locked_axis = Some(Axis::Horizontal);
                        return if ax > 0.0 {
                            HorizontalScrollDecision::ScrollHorizontal(delta_x)
                        } else {
                            HorizontalScrollDecision::ConsumeNoOp
                        };
                    }
                    self.locked_axis = Some(Axis::Vertical);
                    return HorizontalScrollDecision::PassThrough;
                }

                // While undecided under threshold, stay responsive to horizontal-leaning motion
                // without prematurely locking out vertical scrolling.
                if ax > ay {
                    HorizontalScrollDecision::ScrollHorizontal(delta_x)
                } else {
                    HorizontalScrollDecision::PassThrough
                }
            }
        }
    }
}

/// Applies a horizontal scroll delta with strict `[ -max_x, 0 ]` clamping so hitting an edge
/// never accumulates invisible overscroll that would delay reversing direction.
fn apply_clamped_horizontal_delta(current_x: f32, max_x: f32, delta_x: f32) -> Option<f32> {
    if !current_x.is_finite() || !max_x.is_finite() || !delta_x.is_finite() || max_x <= 0.0 {
        return None;
    }
    let clamped_current = current_x.clamp(-max_x, 0.0);
    let next = (clamped_current + delta_x).clamp(-max_x, 0.0);
    if (next - clamped_current).abs() > f32::EPSILON {
        Some(next)
    } else {
        None
    }
}

/// Unified capture-phase scroll overlay for [`HorizontalScrollBox`].
///
/// Handles touchpad two-finger horizontal swipes, horizontal wheel (`WM_MOUSEHWHEEL`), and
/// `Shift + Wheel` in the capture phase (winning over ancestor vertical scrollers when a
/// horizontal gesture is active while staying inert when occluded by dialogs/menus), and
/// cleanly passes vertical scrolls through to the parent document.
struct HorizontalScrollOverlay {
    id: ElementId,
    scroll_handle: ScrollHandle,
}

impl Element for HorizontalScrollOverlay {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style {
            position: Position::Absolute,
            ..Default::default()
        };
        style.inset.top = px(0.0).into();
        style.inset.right = px(0.0).into();
        style.inset.bottom = px(0.0).into();
        style.inset.left = px(0.0).into();
        style.size.width = relative(1.0).into();
        style.size.height = relative(1.0).into();
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        _cx: &mut App,
    ) {
        let bounds = hitbox.bounds;
        let hitbox_id = hitbox.id;
        let scroll_handle = self.scroll_handle.clone();
        let line_height = window.line_height();
        let view_id = window.current_view();
        let gesture_lock = global_id
            .map(|global_id| {
                window.with_element_state::<Rc<RefCell<HorizontalGestureLock>>, _>(
                    global_id,
                    |state, _| {
                        let state = state.unwrap_or_default();
                        (state.clone(), state)
                    },
                )
            })
            .unwrap_or_default();

        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                if !(phase.capture()
                    && !event.modifiers.control
                    && hitbox_id.should_handle_scroll(window))
                {
                    return;
                }

                let max_x: f32 = scroll_handle.max_offset().x.into();
                let has_overflow = max_x > MIN_HORIZONTAL_OVERFLOW;
                let delta = event.delta.pixel_delta(line_height);
                let dx: f32 = delta.x.into();
                let dy: f32 = delta.y.into();

                let decision = gesture_lock.borrow_mut().classify(ScrollSample {
                    delta_x: dx,
                    delta_y: dy,
                    is_precise: event.delta.precise(),
                    touch_phase: event.touch_phase,
                    shift_held: event.modifiers.shift,
                    has_horizontal_overflow: has_overflow,
                    now: Instant::now(),
                });

                match decision {
                    HorizontalScrollDecision::ScrollHorizontal(scroll_dx) => {
                        let mut offset = scroll_handle.offset();
                        let current_x: f32 = offset.x.into();
                        if let Some(next_x) =
                            apply_clamped_horizontal_delta(current_x, max_x, scroll_dx)
                        {
                            offset.x = px(next_x);
                            scroll_handle.set_offset(offset);
                            cx.notify(view_id);
                        }
                        // Always consume horizontal gestures over an overflowing block (even at
                        // the left/right edge) so inertia or Shift+Wheel never jumps the page.
                        cx.stop_propagation();
                    }
                    HorizontalScrollDecision::ConsumeNoOp => {
                        cx.stop_propagation();
                    }
                    HorizontalScrollDecision::PassThrough => {}
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touchpad(dx: f32, dy: f32, touch_phase: TouchPhase, now: Instant) -> ScrollSample {
        ScrollSample {
            delta_x: dx,
            delta_y: dy,
            is_precise: true,
            touch_phase,
            shift_held: false,
            has_horizontal_overflow: true,
            now,
        }
    }

    #[test]
    fn touchpad_horizontal_swipe_recovers_from_initial_vertical_jitter() {
        let mut lock = HorizontalGestureLock::default();
        let t0 = Instant::now();

        // Sub-pixel initial contact settle with slight vertical bias should NOT lock Vertical.
        assert_eq!(
            lock.classify(touchpad(-0.1, -0.35, TouchPhase::Started, t0)),
            HorizontalScrollDecision::PassThrough
        );
        assert_eq!(lock.locked_axis, None);

        // Subsequent smooth 120Hz horizontal swipe (< 6px/frame) must immediately scroll sideways.
        assert_eq!(
            lock.classify(touchpad(
                -1.8,
                -0.2,
                TouchPhase::Moved,
                t0 + Duration::from_millis(8),
            )),
            HorizontalScrollDecision::ScrollHorizontal(-1.8)
        );
        assert_eq!(
            lock.classify(touchpad(
                -2.4,
                0.0,
                TouchPhase::Moved,
                t0 + Duration::from_millis(16),
            )),
            HorizontalScrollDecision::ScrollHorizontal(-2.4)
        );
        assert_eq!(lock.locked_axis, Some(Axis::Horizontal));

        // Mild diagonal wobble mid-swipe stays horizontally locked and keeps scrolling sideways.
        assert_eq!(
            lock.classify(touchpad(
                -3.0,
                -1.2,
                TouchPhase::Moved,
                t0 + Duration::from_millis(24),
            )),
            HorizontalScrollDecision::ScrollHorizontal(-3.0)
        );
    }

    #[test]
    fn touchpad_vertical_scroll_passes_through_and_can_pivot_horizontally() {
        let mut lock = HorizontalGestureLock::default();
        let t0 = Instant::now();

        // Clear vertical scroll passes straight to parent document.
        assert_eq!(
            lock.classify(touchpad(-0.4, -8.0, TouchPhase::Started, t0)),
            HorizontalScrollDecision::PassThrough
        );
        assert_eq!(lock.locked_axis, Some(Axis::Vertical));

        // Pure horizontal rail frame from Windows DirectManipulation unlocks immediately.
        assert_eq!(
            lock.classify(touchpad(
                -1.5,
                0.0,
                TouchPhase::Moved,
                t0 + Duration::from_millis(12),
            )),
            HorizontalScrollDecision::ScrollHorizontal(-1.5)
        );
        assert_eq!(lock.locked_axis, Some(Axis::Horizontal));

        // TouchPhase::Ended resets lock and passes through.
        assert_eq!(
            lock.classify(touchpad(
                0.0,
                0.0,
                TouchPhase::Ended,
                t0 + Duration::from_millis(24),
            )),
            HorizontalScrollDecision::PassThrough
        );
        assert_eq!(lock.locked_axis, None);
    }

    #[test]
    fn vertical_lock_unlocks_on_sustained_small_horizontal_frames() {
        let mut lock = HorizontalGestureLock::default();
        let t0 = Instant::now();

        assert_eq!(
            lock.classify(touchpad(0.0, -5.0, TouchPhase::Started, t0)),
            HorizontalScrollDecision::PassThrough
        );
        assert_eq!(lock.locked_axis, Some(Axis::Vertical));

        // Frame 1: 2.0px horizontal with slight vertical component (not yet >= 3.5px).
        assert_eq!(
            lock.classify(touchpad(
                -2.0,
                -0.4,
                TouchPhase::Moved,
                t0 + Duration::from_millis(10),
            )),
            HorizontalScrollDecision::PassThrough
        );
        // Frame 2: cumulative 4.0px horizontal (>= 3.5px) unlocks even though each frame < 6px!
        assert_eq!(
            lock.classify(touchpad(
                -2.0,
                -0.4,
                TouchPhase::Moved,
                t0 + Duration::from_millis(20),
            )),
            HorizontalScrollDecision::ScrollHorizontal(-2.0)
        );
        assert_eq!(lock.locked_axis, Some(Axis::Horizontal));
    }

    #[test]
    fn line_wheel_and_shift_wheel_behave_correctly() {
        let mut lock = HorizontalGestureLock::default();
        let t0 = Instant::now();

        // Plain vertical mouse wheel never trapped.
        assert_eq!(
            lock.classify(ScrollSample {
                delta_x: 0.0,
                delta_y: -60.0,
                is_precise: false,
                touch_phase: TouchPhase::Moved,
                shift_held: false,
                has_horizontal_overflow: true,
                now: t0,
            }),
            HorizontalScrollDecision::PassThrough
        );
        // WM_MOUSEHWHEEL (horizontal line delta).
        assert_eq!(
            lock.classify(ScrollSample {
                delta_x: -60.0,
                delta_y: 0.0,
                is_precise: false,
                touch_phase: TouchPhase::Moved,
                shift_held: false,
                has_horizontal_overflow: true,
                now: t0,
            }),
            HorizontalScrollDecision::ScrollHorizontal(-60.0)
        );
        // Windows Shift + Wheel (mapped to delta.x by platform).
        assert_eq!(
            lock.classify(ScrollSample {
                delta_x: -60.0,
                delta_y: 0.0,
                is_precise: false,
                touch_phase: TouchPhase::Moved,
                shift_held: true,
                has_horizontal_overflow: true,
                now: t0,
            }),
            HorizontalScrollDecision::ScrollHorizontal(-60.0)
        );
        // macOS/Linux Shift + Wheel (stays on delta.y).
        assert_eq!(
            lock.classify(ScrollSample {
                delta_x: 0.0,
                delta_y: -60.0,
                is_precise: false,
                touch_phase: TouchPhase::Moved,
                shift_held: true,
                has_horizontal_overflow: true,
                now: t0,
            }),
            HorizontalScrollDecision::ScrollHorizontal(-60.0)
        );
        // Non-overflowing block always passes through.
        assert_eq!(
            lock.classify(ScrollSample {
                delta_x: -40.0,
                delta_y: 0.0,
                is_precise: true,
                touch_phase: TouchPhase::Started,
                shift_held: false,
                has_horizontal_overflow: false,
                now: t0,
            }),
            HorizontalScrollDecision::PassThrough
        );
        // Non-finite values are safely ignored.
        assert_eq!(
            lock.classify(touchpad(f32::NAN, 0.0, TouchPhase::Moved, t0)),
            HorizontalScrollDecision::PassThrough
        );
    }

    #[test]
    fn gesture_gap_resets_axis_lock_without_ended_phase() {
        let mut lock = HorizontalGestureLock::default();
        let t0 = Instant::now();

        assert_eq!(
            lock.classify(touchpad(0.0, -8.0, TouchPhase::Started, t0)),
            HorizontalScrollDecision::PassThrough
        );
        assert_eq!(lock.locked_axis, Some(Axis::Vertical));

        // After >= 80ms pause, a new horizontal swipe starts cleanly without TouchPhase::Ended.
        assert_eq!(
            lock.classify(touchpad(
                -2.5,
                -0.3,
                TouchPhase::Moved,
                t0 + Duration::from_millis(100),
            )),
            HorizontalScrollDecision::ScrollHorizontal(-2.5)
        );
        assert_eq!(lock.locked_axis, Some(Axis::Horizontal));
    }

    #[test]
    fn clamped_horizontal_delta_prevents_overscroll_accumulation() {
        // At left edge, swiping right is a no-op (never goes positive).
        assert_eq!(apply_clamped_horizontal_delta(0.0, 200.0, 25.0), None);
        // Scrolling right (negative delta) moves smoothly and clamps at -max_x.
        assert_eq!(
            apply_clamped_horizontal_delta(0.0, 200.0, -45.0),
            Some(-45.0)
        );
        assert_eq!(
            apply_clamped_horizontal_delta(-180.0, 200.0, -50.0),
            Some(-200.0)
        );
        // At right edge, further negative delta does not overshoot past -200.0.
        assert_eq!(apply_clamped_horizontal_delta(-200.0, 200.0, -50.0), None);
        // Reversing immediately from right edge moves right away with zero dead-zone.
        assert_eq!(
            apply_clamped_horizontal_delta(-200.0, 200.0, 12.0),
            Some(-188.0)
        );
    }
}
