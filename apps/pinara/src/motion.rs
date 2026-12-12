//! Unified motion & transition helpers built on `gpui-kit 0.13.0` (`gpui_base::motion`).
//!
//! All helpers automatically respect `cx.reduce_motion()` (snapping immediately to the target
//! state without scheduling frames) and stop requesting frames once settled at rest.

use std::time::Duration;

use gpui_kit::base::{MotionReveal, Spring, TransitionId, spring};
use gpui_kit::component::{ActiveTheme as _, Icon};
use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, App, Context, ElementId, Hsla, IntoElement as _,
    ParentElement as _, Pixels, Styled as _, Window, div, ease_out_quint, percentage, px,
};

use crate::icons::PinaraIcon;

/// Settling threshold for normalized `0.0..=1.0` reveal springs.
pub const REVEAL_UNMOUNT_EPSILON: f32 = 0.004;

/// Settling threshold in logical pixels for sliding layout panels (sidebar / bottom panel).
pub const PANEL_UNMOUNT_PX: f32 = 0.5;

/// Critically damped spring for major workbench panels (sidebar width, bottom panel height).
///
/// Uses pixel-appropriate settling epsilon (`0.5px`) and disables travel while a resize handle
/// is actively dragged so the panel tracks the pointer 1:1 with zero lag.
pub fn panel_spring(dragging: bool) -> Spring {
    Spring::new(Duration::from_millis(220))
        .with_damping(1.0)
        .with_epsilon(0.5)
        .with_travel(!dragging)
}

/// Critically damped spring for collapsible sections, inline drawers, and chevron rotation.
pub fn reveal_spring(cx: &App) -> Spring {
    cx.theme().motion_tokens().spring_control
}

/// Slightly brisker spring for floating modal backdrop & card entrance/exit.
pub fn modal_spring() -> Spring {
    Spring::new(Duration::from_millis(190))
        .with_damping(1.0)
        .with_epsilon(0.002)
}

/// Samples a normalized `0.0..=1.0` reveal progress for a boolean open/closed state.
pub fn sample_open_progress(
    id: impl Into<TransitionId>,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let target = if open { 1.0_f32 } else { 0.0_f32 };
    spring(id, target, reveal_spring(cx), window, cx).clamp(0.0, 1.0)
}

/// Samples a pixel dimension spring for a collapsible & resizable workbench panel.
pub fn sample_panel_extent(
    id: impl Into<TransitionId>,
    open: bool,
    open_extent: Pixels,
    dragging: bool,
    window: &mut Window,
    cx: &mut App,
) -> Pixels {
    let target = if open { open_extent } else { px(0.) };
    spring(id, target, panel_spring(dragging), window, cx).max(px(0.))
}

/// Sample once per frame for both the header and body. Keep closing content mounted
/// until the sidebar no longer occupies any visible space.
pub fn sample_sidebar_width(
    id: impl Into<TransitionId>,
    open: bool,
    width: Pixels,
    dragging: bool,
    window: &mut Window,
    cx: &mut App,
) -> Option<Pixels> {
    let extent = sample_panel_extent(id, open, width, dragging, window, cx);
    (open || extent > px(PANEL_UNMOUNT_PX)).then_some(extent)
}

/// Renders a disclosure chevron that smoothly rotates `0°` (collapsed, right) ↔ `90°` (expanded, down).
pub fn animated_chevron(
    id: impl Into<ElementId>,
    expanded: bool,
    size_px: f32,
    color: Hsla,
    window: &mut Window,
    cx: &mut App,
) -> Icon {
    let progress = sample_open_progress((id.into(), "chevron"), expanded, window, cx);
    PinaraIcon::ChevronRight
        .sized(size_px)
        .text_color(color)
        .rotate(percentage(0.25 * progress))
}

/// Wraps already-built vertical content in a measured, clipped `MotionReveal` with subtle fade.
pub fn wrap_collapsible_reveal(
    id: impl Into<ElementId>,
    progress: f32,
    content: AnyElement,
) -> AnyElement {
    let progress = progress.clamp(0.0, 1.0);
    let fade = (0.15 + 0.85 * progress).clamp(0.0, 1.0);
    let wrapped = div()
        .w_full()
        .opacity(fade)
        .child(content)
        .into_any_element();
    div()
        .w_full()
        .flex_shrink_0()
        .child(MotionReveal::new((id.into(), "reveal"), progress, wrapped))
        .into_any_element()
}

/// Smoothly reveals or collapses vertical content using a measured, clipped `MotionReveal` driven
/// by a critically damped spring, while preserving `&mut Context<V>` for interactive listeners.
///
/// - `build_content` is only invoked while `open` is true or the closing spring is still in flight.
/// - Once settled closed (`!open && progress <= REVEAL_UNMOUNT_EPSILON`), returns `None` so closed
///   sections incur zero layout or paint cost.
pub fn collapsible_reveal<V: 'static>(
    id: impl Into<ElementId>,
    open: bool,
    window: &mut Window,
    cx: &mut Context<V>,
    build_content: impl FnOnce(&mut Window, &mut Context<V>) -> AnyElement,
) -> Option<AnyElement> {
    let id: ElementId = id.into();
    let progress = sample_open_progress((id.clone(), "spring"), open, window, cx);
    if !open && progress <= REVEAL_UNMOUNT_EPSILON {
        return None;
    }

    let content = build_content(window, cx);
    Some(wrap_collapsible_reveal(id, progress, content))
}

/// Wraps a newly mounted view/panel/banner in a subtle, fast fade-in (and optional vertical slide).
///
/// Key `id` should change when the logical content switches (e.g. tab/view variant or banner id).
pub fn enter_fade_slide(
    id: impl Into<ElementId>,
    slide_y_px: f32,
    duration_ms: u64,
    content: AnyElement,
) -> AnyElement {
    div()
        .w_full()
        .child(content)
        .with_animation(
            id,
            Animation::new(Duration::from_millis(duration_ms)).with_easing(ease_out_quint()),
            move |el, delta| {
                let d = delta.clamp(0.0, 1.0);
                let mut el = el.opacity(0.25 + 0.75 * d);
                if slide_y_px.abs() > 0.01 {
                    el = el.mt(px(slide_y_px * (1.0 - d)));
                }
                el
            },
        )
        .into_any_element()
}

/// Wraps a full-size view container (such as sidebar view switch or bottom panel tab body) in a
/// quick, crisp cross-fade without altering its `flex_1().min_h_0()` layout geometry.
pub fn tab_body_fade(id: impl Into<ElementId>, content: AnyElement) -> AnyElement {
    div()
        .w_full()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(content)
        .with_animation(
            id,
            Animation::new(Duration::from_millis(130)).with_easing(ease_out_quint()),
            |el, delta| el.opacity(0.55 + 0.45 * delta.clamp(0.0, 1.0)),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::Duration;

    use gpui_kit::base::{ReduceMotionPreference, set_reduce_motion_preference};
    use gpui_kit::{Context, IntoElement, Pixels, Render, TestAppContext, Window, div, px};

    use super::*;

    struct MotionHarness {
        panel_open: bool,
        panel_extent: Pixels,
        dragging: bool,
        section_open: bool,
        last_panel_extent: Rc<Cell<Pixels>>,
        last_section_mounted: Rc<Cell<bool>>,
    }

    impl Render for MotionHarness {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let extent = sample_panel_extent(
                "test-panel",
                self.panel_open,
                self.panel_extent,
                self.dragging,
                window,
                cx,
            );
            self.last_panel_extent.set(extent);

            let section = collapsible_reveal(
                "test-section",
                self.section_open,
                window,
                cx,
                |_window, _cx| div().w_full().h(px(48.)).into_any_element(),
            );
            self.last_section_mounted.set(section.is_some());

            div()
                .w(px(600.))
                .h(px(400.))
                .child(div().w(extent).h(px(20.)))
                .children(section)
        }
    }

    fn redraw(cx: &mut gpui_kit::VisualTestContext) {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
    }

    #[gpui_kit::test]
    fn panel_and_collapsible_animate_smoothly_and_unmount_when_settled(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let last_extent = Rc::new(Cell::new(px(0.)));
        let last_mounted = Rc::new(Cell::new(false));
        let (view, cx) = cx.add_window_view({
            let last_extent = last_extent.clone();
            let last_mounted = last_mounted.clone();
            move |_, _| MotionHarness {
                panel_open: true,
                panel_extent: px(300.),
                dragging: false,
                section_open: false,
                last_panel_extent: last_extent,
                last_section_mounted: last_mounted,
            }
        });

        redraw(cx);
        assert_eq!(last_extent.get(), px(300.));
        assert!(!last_mounted.get());

        // Collapse panel and expand section simultaneously.
        view.update(cx, |this, cx| {
            this.panel_open = false;
            this.section_open = true;
            cx.notify();
        });
        redraw(cx);
        assert!(
            last_mounted.get(),
            "opening section should mount immediately"
        );

        cx.executor().advance_clock(Duration::from_millis(64));
        redraw(cx);
        let mid_extent = last_extent.get();
        assert!(
            mid_extent > px(0.) && mid_extent < px(300.),
            "panel should pass through intermediate width while collapsing, got {mid_extent:?}"
        );

        // Advance until settled closed; section stays mounted while open.
        for _ in 0..80 {
            cx.executor().advance_clock(Duration::from_millis(16));
            redraw(cx);
        }
        assert_eq!(last_extent.get(), px(0.));
        assert!(last_mounted.get());

        // Dragging snaps panel extent immediately without spring lag.
        view.update(cx, |this, cx| {
            this.panel_open = true;
            this.panel_extent = px(380.);
            this.dragging = true;
            cx.notify();
        });
        redraw(cx);
        assert_eq!(last_extent.get(), px(380.));

        // Closing section stays mounted during animation, then unmounts once settled.
        view.update(cx, |this, cx| {
            this.dragging = false;
            this.section_open = false;
            cx.notify();
        });
        let mut closing_frames = 0;
        redraw(cx);
        while last_mounted.get() {
            closing_frames += 1;
            assert!(
                closing_frames < 100,
                "closing section never settled/unmounted"
            );
            cx.executor().advance_clock(Duration::from_millis(16));
            redraw(cx);
        }
        assert!(
            closing_frames > 1,
            "closing section should animate over multiple frames before unmounting"
        );
    }

    #[gpui_kit::test]
    fn reduce_motion_snaps_panel_and_collapsible_immediately(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            set_reduce_motion_preference(ReduceMotionPreference::Reduce, cx);
        });
        let last_extent = Rc::new(Cell::new(px(0.)));
        let last_mounted = Rc::new(Cell::new(false));
        let (view, cx) = cx.add_window_view({
            let last_extent = last_extent.clone();
            let last_mounted = last_mounted.clone();
            move |_, _| MotionHarness {
                panel_open: true,
                panel_extent: px(300.),
                dragging: false,
                section_open: true,
                last_panel_extent: last_extent,
                last_section_mounted: last_mounted,
            }
        });

        redraw(cx);
        assert_eq!(last_extent.get(), px(300.));
        assert!(last_mounted.get());

        view.update(cx, |this, cx| {
            this.panel_open = false;
            this.section_open = false;
            cx.notify();
        });
        redraw(cx);
        assert_eq!(last_extent.get(), px(0.));
        assert!(
            !last_mounted.get(),
            "reduced motion should collapse and unmount immediately on the first frame"
        );
    }
}
