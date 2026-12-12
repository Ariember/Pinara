use std::{
    cell::RefCell,
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui_kit::base::input::{
    CursorBlink, DiagnosticColors, InputEditorStyle, InputEvent, MoveDown, MoveLeft, MoveRight,
    MoveUp, RopeExt as _,
};
use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _,
    button::{Button, ButtonRounded, ButtonVariants as _},
    input::EditorState,
};
use gpui_kit::{
    App, Bounds, ContentMask, Entity, Hsla, IntoElement as _, Pixels, Point, Styled as _,
    Subscription, Task, Window, fill, point, px, size,
};
use pinara_core::settings::{CursorMotion, TerminalCursorStyle};

use super::{GuideSettings, markers};

#[derive(Default)]
pub(super) struct CaretClock {
    activity: Option<Activity>,
    policy: Option<CursorBlink>,
    started: Option<Instant>,
    scheduled: bool,
    generation: u64,
    task: Option<Task<()>>,
    motion: Option<Box<MotionState>>,
}

#[derive(PartialEq, Eq)]
struct Activity {
    selections: Vec<(Range<usize>, bool)>,
    version: usize,
    composing: bool,
}

pub(super) struct CaretPaint {
    clip: Bounds<Pixels>,
    bounds: Vec<Bounds<Pixels>>,
    color: Hsla,
}

#[derive(Default)]
struct MotionHistory {
    previous: Option<MotionFrame>,
    travel: Option<(Point<Pixels>, Instant)>,
    keyboard_target: Option<usize>,
}

struct MotionState {
    history: MotionHistory,
    _keys: Subscription,
    _blur: Subscription,
}

#[derive(Clone, Copy)]
struct MotionFrame {
    cursor: usize,
    caret: Bounds<Pixels>,
    clip: Bounds<Pixels>,
    scroll_x: Pixels,
    scroll_y: f64,
    line_height: Pixels,
    display_version: usize,
    scale: f32,
}

impl MotionHistory {
    fn origin(
        &mut self,
        current: MotionFrame,
        duration: Duration,
        now: Instant,
    ) -> Option<Point<Pixels>> {
        let keyboard_target = self.keyboard_target.take();
        let previous = self.previous.replace(current)?;
        let target = current.caret.origin;
        let interpolate = |(from, started): (Point<Pixels>, Instant), to: Point<Pixels>| {
            let t = now.saturating_duration_since(started).as_secs_f32() / duration.as_secs_f32();
            (t < 1.).then(|| from + (to - from) * (t * (2. - t)))
        };
        if previous.clip != current.clip
            || previous.scroll_x != current.scroll_x
            || previous.scroll_y != current.scroll_y
            || previous.line_height != current.line_height
            || previous.display_version != current.display_version
            || previous.scale != current.scale
            || previous.caret.size != current.caret.size
        {
            self.travel = None;
        } else if previous.cursor != current.cursor || previous.caret.origin != target {
            let from = self
                .travel
                .and_then(|travel| interpolate(travel, previous.caret.origin))
                .unwrap_or(previous.caret.origin);
            let delta = target - from;
            self.travel = (keyboard_target == Some(current.cursor)
                && previous.cursor != current.cursor
                && from != target
                && delta.x.abs() <= current.line_height * 3.
                && delta.y.abs() <= current.line_height * 1.5)
                .then_some((from, now));
        }
        let origin = self.travel.and_then(|travel| interpolate(travel, target));
        if origin.is_none() {
            self.travel = None;
        }
        origin
    }
}

fn animated_caret(
    entity: &Entity<EditorState>,
    clock: &Rc<RefCell<CaretClock>>,
    duration: Duration,
    window: &Window,
    cx: &mut App,
) -> Option<(Bounds<Pixels>, Bounds<Pixels>)> {
    let state = entity.read(cx);
    let frame = (|| {
        if state.is_composing()
            || !matches!(state.selections().as_slice(), [(range, _)] if range.is_empty())
        {
            return None;
        }
        let geometry = state.prepaint_caret_geometry()?;
        let caret = geometry.cursor_bounds();
        let clip = markers::text_clip(state, window)?;
        if !clip.contains(&caret.origin) || !clip.contains(&caret.bottom_right()) {
            return None;
        }
        Some(MotionFrame {
            cursor: state.cursor(),
            caret,
            clip,
            scroll_x: geometry.scroll_offset().x,
            scroll_y: state.scroll_y_f64(),
            line_height: geometry.line_height(),
            display_version: state.display_map().version(),
            scale: window.scale_factor(),
        })
    })();
    let mut clock_ref = clock.borrow_mut();
    let Some(frame) = frame else {
        if let Some(motion) = &mut clock_ref.motion {
            motion.history = MotionHistory::default();
        }
        return None;
    };
    let motion = clock_ref.motion.get_or_insert_with(|| {
        let editor = entity.downgrade();
        let weak = Rc::downgrade(clock);
        let keys = cx.observe_keystrokes(move |event, window, cx| {
            let (Some(clock), Some(editor)) = (weak.upgrade(), editor.upgrade()) else {
                return;
            };
            let state = editor.read(cx);
            if !state.presentation().focus_handle().is_focused(window) {
                return;
            }
            let target = event.action.as_deref().and_then(|action| {
                let action = action.as_any();
                (action.is::<MoveLeft>()
                    || action.is::<MoveRight>()
                    || action.is::<MoveUp>()
                    || action.is::<MoveDown>())
                .then(|| state.cursor())
            });
            if let Some(motion) = &mut clock.borrow_mut().motion {
                motion.history.keyboard_target = target;
            }
        });
        let weak = Rc::downgrade(clock);
        let blur = cx.subscribe(entity, move |_, event: &InputEvent, _| {
            if matches!(event, InputEvent::Blur)
                && let Some(clock) = weak.upgrade()
                && let Some(motion) = &mut clock.borrow_mut().motion
            {
                motion.history = MotionHistory::default();
            }
        });
        Box::new(MotionState {
            history: MotionHistory::default(),
            _keys: keys,
            _blur: blur,
        })
    });
    let now = cx.background_executor().now();
    let origin = motion.history.origin(frame, duration, now)?;
    window.request_animation_frame();
    Some((Bounds::new(origin, frame.caret.size), frame.clip))
}

pub(super) fn prepare(
    entity: &Entity<EditorState>,
    settings: &GuideSettings,
    clock: &Rc<RefCell<CaretClock>>,
    window: &mut Window,
    cx: &mut App,
) -> Option<CaretPaint> {
    let duration = match settings.cursor_motion {
        CursorMotion::Off => None,
        CursorMotion::Quick => Some(Duration::from_millis(65)),
        CursorMotion::Glide => Some(Duration::from_millis(150)),
    };
    let duration = duration.filter(|_| !cx.reduce_motion());
    if duration.is_none() && settings.cursor_motion != CursorMotion::Off {
        clock.borrow_mut().motion = None;
    }
    let bar = settings.cursor_style == TerminalCursorStyle::Bar;
    if bar && duration.is_none() {
        return None;
    }
    let animated =
        duration.and_then(|duration| animated_caret(entity, clock, duration, window, cx));
    if bar {
        let (mut caret, clip) = animated?;
        let scale = window.scale_factor();
        caret.origin.x = (caret.origin.x * scale).round() / scale;
        caret.size.width = (caret.size.width * scale).round().max(px(1.)) / scale;
        return Some(CaretPaint {
            clip,
            bounds: vec![caret],
            color: cx.theme().caret,
        });
    }
    let state = entity.read(cx);
    if !state.presentation().focus_handle().is_focused(window)
        || state.presentation().is_disabled()
        || !window.is_window_active()
    {
        *clock.borrow_mut() = CaretClock::default();
        return None;
    }
    let activity = Activity {
        selections: state.selections(),
        version: state.display_map().version(),
        composing: state.is_composing(),
    };
    if !tick(activity, entity, clock, window, cx) {
        return None;
    }
    let state = entity.read(cx);
    let clip = markers::text_clip(state, window)?;
    let geometry = state.prepaint_caret_geometry()?;
    let font = markers::editor_font(settings, cx);
    let cell = markers::shape(
        "0",
        &font,
        cx.theme().mono_font_size,
        cx.theme().caret,
        window,
    )
    .width
    .max(px(1.));
    let primary = animated.map_or_else(|| geometry.cursor_bounds(), |(bounds, _)| bounds);
    let mut bounds = Vec::new();
    for (index, (range, reversed)) in state.selections().iter().enumerate() {
        let offset = if *reversed { range.start } else { range.end };
        let native = if index == 0 {
            primary
        } else {
            let Some(mut bounds) = state.range_to_bounds(&(offset..offset)) else {
                continue;
            };
            bounds.origin.y += (geometry.line_height() - primary.size.height) * 0.5;
            bounds.size.height = primary.size.height;
            bounds
        };
        let next = offset + state.text().char_at(offset).map_or(0, char::len_utf8);
        let width = state
            .range_to_bounds(&(offset..next))
            .filter(|bounds| bounds.size.height <= geometry.line_height() + px(0.5))
            .map_or(cell, |bounds| bounds.size.width.max(cell));
        bounds.push(cursor_bounds(
            native,
            width,
            settings.cursor_style,
            window.scale_factor(),
        ));
    }
    Some(CaretPaint {
        clip,
        bounds,
        color: cx
            .theme()
            .caret
            .opacity(if settings.cursor_style == TerminalCursorStyle::Block {
                0.42
            } else {
                1.
            }),
    })
}

fn tick(
    activity: Activity,
    editor: &Entity<EditorState>,
    shared: &Rc<RefCell<CaretClock>>,
    window: &Window,
    cx: &App,
) -> bool {
    let now = cx.background_executor().now();
    let policy = cx.theme().cursor_blink;
    let mut clock = shared.borrow_mut();
    if clock.activity.as_ref() != Some(&activity) || clock.policy != Some(policy) {
        clock.activity = Some(activity);
        clock.policy = Some(policy);
        clock.started = Some(now);
        clock.scheduled = false;
        clock.task = None;
        clock.generation = clock.generation.wrapping_add(1);
    }
    let elapsed = now.saturating_duration_since(clock.started.unwrap_or(now));
    let (visible, delay) = blink_phase(policy.interval(), policy.idle_timeout(), elapsed);
    if let Some(delay) = delay {
        if !clock.scheduled {
            clock.scheduled = true;
            let generation = clock.generation;
            let weak = Rc::downgrade(shared);
            let editor = editor.downgrade();
            let timer = cx.background_executor().timer(delay);
            clock.task = Some(window.spawn(cx, async move |cx| {
                timer.await;
                let Some(shared) = weak.upgrade() else { return };
                if shared.borrow().generation != generation {
                    return;
                }
                shared.borrow_mut().scheduled = false;
                let _ = cx.update(|window, cx| {
                    let _ = editor.update(cx, |_, cx| cx.notify());
                    window.refresh();
                });
            }));
        }
    } else {
        clock.task = None;
        clock.scheduled = false;
    }
    visible
}

pub(super) fn blink_phase(
    interval: Option<Duration>,
    idle_timeout: Option<Duration>,
    elapsed: Duration,
) -> (bool, Option<Duration>) {
    let Some(interval) = interval.filter(|interval| !interval.is_zero()) else {
        return (true, None);
    };
    if idle_timeout.is_some_and(|timeout| elapsed >= timeout) {
        return (true, None);
    }
    let phase = elapsed.as_nanos() / interval.as_nanos();
    let nanos = elapsed.as_nanos() % interval.as_nanos();
    let remainder = Duration::new(
        (nanos / 1_000_000_000) as u64,
        (nanos % 1_000_000_000) as u32,
    );
    let mut delay = interval - remainder;
    if let Some(timeout) = idle_timeout {
        delay = delay.min(timeout - elapsed);
    }
    (phase.is_multiple_of(2), Some(delay))
}

pub(super) fn cursor_bounds(
    native: Bounds<Pixels>,
    width: Pixels,
    style: TerminalCursorStyle,
    scale: f32,
) -> Bounds<Pixels> {
    let scale = if scale.is_finite() && scale > 0. {
        scale
    } else {
        1.
    };
    let pixel = px(1. / scale);
    let snap = |value: Pixels| px((f32::from(value) * scale).round() / scale);
    let (top, height, width) = match style {
        TerminalCursorStyle::Bar => (native.top(), native.size.height, pixel),
        TerminalCursorStyle::Block => (native.top(), native.size.height, width),
        TerminalCursorStyle::Underline => (native.bottom() - pixel * 2., pixel * 2., width),
    };
    Bounds::new(
        point(snap(native.left()), snap(top)),
        size(snap(width).max(pixel), snap(height).max(pixel)),
    )
}

pub(super) fn suppress_native(entity: &Entity<EditorState>, cx: &mut App) -> InputEditorStyle {
    let theme = cx.theme();
    let style = InputEditorStyle {
        foreground: theme.foreground,
        muted_foreground: theme.muted_foreground,
        background: theme
            .highlight_theme
            .style
            .editor_background
            .unwrap_or_else(|| theme.input_background()),
        border: theme.border,
        selection: theme.selection,
        caret: theme.caret,
        diagnostics: DiagnosticColors {
            error: theme.highlight_theme.style.status.error(cx),
            warning: theme.highlight_theme.style.status.warning(cx),
            info: theme.highlight_theme.style.status.info(cx),
            hint: theme.highlight_theme.style.status.hint(cx),
        },
        highlight_styles: theme.highlight_theme.clone(),
        editor_invisible: theme.highlight_theme.style.editor_invisible,
        editor_active_line: theme.highlight_theme.style.editor_active_line,
        editor_gutter_background: theme.highlight_theme.style.editor_gutter_background,
        fold_icon_renderer: Some(Rc::new(|row, folded| {
            Button::new(("fold-icon", row))
                .ghost()
                .icon(if folded {
                    crate::icons::PinaraIcon::ChevronRight
                } else {
                    crate::icons::PinaraIcon::ChevronDown
                })
                .xsmall()
                .rounded(ButtonRounded::Small)
                .size(px(14.))
                .selected(folded)
                .into_any_element()
        })),
    };
    let mut hidden = style.clone();
    hidden.caret.a = 0.;
    // The locked editor exposes caret ink only; override it after prepaint and restore after paint.
    entity.update(cx, |state, _| state.set_editor_style(hidden));
    style
}

impl CaretPaint {
    pub(super) fn paint(&self, window: &mut Window) {
        window.with_content_mask(Some(ContentMask { bounds: self.clip }), |window| {
            for bounds in &self.bounds {
                window.paint_quad(fill(*bounds, self.color));
            }
        });
    }
}
