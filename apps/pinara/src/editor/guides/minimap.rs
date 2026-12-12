use std::{cell::RefCell, ops::Range, rc::Rc};

use gpui_kit::base::input::{Rope, RopeExt as _};
use gpui_kit::component::{ActiveTheme as _, input::EditorState};
use gpui_kit::{
    AnyElement, App, Bounds, ContentMask, CursorStyle, Element, ElementId, Entity, GlobalElementId,
    Hitbox, HitboxBehavior, InspectorElementId, IntoElement as _, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Styled as _,
    WeakEntity, Window, div, fill, point, px, size,
};

const WIDTH: f32 = 88.;
const MAX_SAMPLES: usize = 512;
const MAX_COLUMNS: usize = 80;
const MAX_SAMPLE_CHARS: usize = 256;

#[derive(Default)]
pub(super) struct MinimapState {
    key: Option<(usize, usize, usize, usize)>,
    samples: Vec<Sample>,
    drag: Option<f32>,
}

struct Sample {
    row: usize,
    runs: Vec<Range<usize>>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ScrollGeometry {
    pub(super) track_height: f32,
    pub(super) content_height: f64,
    pub(super) viewport_height: f64,
    pub(super) thumb_top: f32,
    pub(super) thumb_height: f32,
}

impl ScrollGeometry {
    pub(super) fn new(
        track_height: f32,
        content_height: f64,
        viewport_height: f64,
        scroll_y: f64,
    ) -> Option<Self> {
        if !track_height.is_finite()
            || track_height <= 0.
            || !content_height.is_finite()
            || content_height <= 0.
            || !viewport_height.is_finite()
            || viewport_height <= 0.
            || !scroll_y.is_finite()
        {
            return None;
        }
        let content_height = content_height.max(viewport_height);
        let thumb_height = (track_height as f64 * viewport_height / content_height)
            .max(14.)
            .min(track_height as f64) as f32;
        let maximum = content_height - viewport_height;
        let fraction = if maximum > 0. {
            (-scroll_y / maximum).clamp(0., 1.)
        } else {
            0.
        };
        Some(Self {
            track_height,
            content_height,
            viewport_height,
            thumb_top: (track_height - thumb_height) * fraction as f32,
            thumb_height,
        })
    }

    pub(super) fn scroll_for_pointer(self, y: f32, grab: f32) -> f64 {
        let travel = self.track_height - self.thumb_height;
        if travel <= 0. || !y.is_finite() || !grab.is_finite() {
            return 0.;
        }
        let fraction = ((y - grab) / travel).clamp(0., 1.);
        -(self.content_height - self.viewport_height) * fraction as f64
    }

    fn grab_at(self, y: f32) -> f32 {
        if y >= self.thumb_top && y <= self.thumb_top + self.thumb_height {
            y - self.thumb_top
        } else {
            self.thumb_height * 0.5
        }
    }
}

pub(super) fn element(
    state: &Entity<EditorState>,
    cache: Rc<RefCell<MinimapState>>,
    tab_width: usize,
) -> AnyElement {
    div()
        .w(px(WIDTH))
        .h_full()
        .flex_shrink_0()
        .overflow_hidden()
        .child(Minimap {
            editor: state.downgrade(),
            cache,
            tab_width,
        })
        .into_any_element()
}

struct Minimap {
    editor: WeakEntity<EditorState>,
    cache: Rc<RefCell<MinimapState>>,
    tab_width: usize,
}

struct MinimapPaint {
    hitbox: Hitbox,
    geometry: ScrollGeometry,
    bounds: Bounds<Pixels>,
    line_height: f64,
}

impl Element for Minimap {
    type RequestLayoutState = ();
    type PrepaintState = Option<MinimapPaint>;

    fn id(&self) -> Option<ElementId> {
        None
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
        let mut style = gpui_kit::Style::default();
        style.size.width = gpui_kit::relative(1.).into();
        style.size.height = gpui_kit::relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let editor = self.editor.upgrade()?;
        let state = editor.read(cx);
        let line_height = f64::from(f32::from(state.line_height()?));
        let geometry = ScrollGeometry::new(
            f32::from(bounds.size.height),
            state.content_height_f64(),
            f64::from(f32::from(state.input_bounds().size.height)),
            state.scroll_y_f64(),
        )?;
        let map = state.display_map();
        let rows = map.display_row_count();
        let sample_count = rows
            .min(MAX_SAMPLES)
            .min(geometry.track_height.ceil() as usize);
        let key = (map.version(), rows, sample_count, self.tab_width);
        let mut cache = self.cache.borrow_mut();
        if cache.key != Some(key) {
            cache.samples.clear();
            for index in 0..sample_count {
                let row = sample_row(index, sample_count, rows);
                if map.is_spacer_row(row) {
                    continue;
                }
                let start = map
                    .display_row_column_to_offset(row, 0)
                    .min(state.text().len());
                let line = state.text().offset_to_point(start).row;
                let mut end = state.text().line_end_offset(line);
                if row + 1 < rows {
                    let next = map.display_row_column_to_offset(row + 1, 0);
                    if next > start {
                        end = end.min(next);
                    }
                }
                cache.samples.push(Sample {
                    row,
                    runs: text_runs(state.text(), start..end.max(start), self.tab_width),
                });
            }
            cache.key = Some(key);
        }
        Some(MinimapPaint {
            hitbox: window.insert_hitbox(bounds, HitboxBehavior::Normal),
            geometry,
            bounds,
            line_height,
        })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        data: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(data) = data else { return };
        let theme = cx.theme();
        let ink = theme.muted_foreground.opacity(0.7);
        let viewport = theme.primary.opacity(0.12);
        let border = theme.border;
        window.with_content_mask(
            Some(ContentMask {
                bounds: data.bounds,
            }),
            |window| {
                window.paint_quad(fill(
                    data.bounds,
                    theme
                        .highlight_theme
                        .style
                        .editor_background
                        .unwrap_or_else(|| theme.input_background()),
                ));
                let width = (data.bounds.size.width - px(8.)).max(px(1.));
                let cell = width / MAX_COLUMNS as f32;
                let height_scale = data.geometry.track_height as f64 / data.geometry.content_height;
                let row_height = px((data.line_height * height_scale).clamp(1., 2.) as f32);
                for sample in &self.cache.borrow().samples {
                    let y = data.bounds.top()
                        + px((sample.row as f64 * data.line_height * height_scale) as f32);
                    for run in &sample.runs {
                        window.paint_quad(fill(
                            Bounds::new(
                                point(data.bounds.left() + px(4.) + cell * run.start as f32, y),
                                size(cell * (run.end - run.start) as f32, row_height),
                            ),
                            ink,
                        ));
                    }
                }
                let thumb = Bounds::new(
                    point(
                        data.bounds.left(),
                        data.bounds.top() + px(data.geometry.thumb_top),
                    ),
                    size(data.bounds.size.width, px(data.geometry.thumb_height)),
                );
                window.paint_quad(fill(thumb, viewport));
                window.paint_quad(fill(
                    Bounds::new(thumb.origin, size(px(2.), thumb.size.height)),
                    theme.primary.opacity(0.55),
                ));
                window.paint_quad(fill(
                    Bounds::new(data.bounds.origin, size(px(1.), data.bounds.size.height)),
                    border,
                ));
            },
        );
        window.set_cursor_style(CursorStyle::Arrow, &data.hitbox);
        register_interactions(&self.editor, &self.cache, data, window);
    }
}

fn register_interactions(
    editor: &WeakEntity<EditorState>,
    cache: &Rc<RefCell<MinimapState>>,
    data: &MinimapPaint,
    window: &mut Window,
) {
    let hitbox = data.hitbox.clone();
    let geometry = data.geometry;
    let top = data.bounds.top();
    let state = cache.clone();
    let target = editor.clone();
    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
        if phase.bubble() && event.button == MouseButton::Left && hitbox.is_hovered(window) {
            let y = f32::from(event.position.y - top);
            let grab = geometry.grab_at(y);
            state.borrow_mut().drag = Some(grab);
            scroll(&target, geometry.scroll_for_pointer(y, grab), cx);
            cx.stop_propagation();
        }
    });
    let state = cache.clone();
    let target = editor.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
        if !phase.bubble() {
            return;
        }
        let Some(grab) = state.borrow().drag else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            state.borrow_mut().drag = None;
            return;
        }
        scroll(
            &target,
            geometry.scroll_for_pointer(f32::from(event.position.y - top), grab),
            cx,
        );
        cx.stop_propagation();
    });
    let state = cache.clone();
    window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
        if phase.bubble()
            && event.button == MouseButton::Left
            && state.borrow_mut().drag.take().is_some()
        {
            cx.stop_propagation();
        }
    });
}

fn scroll(editor: &WeakEntity<EditorState>, y: f64, cx: &mut App) {
    let _ = editor.update(cx, |state, cx| state.set_scroll_y_f64(y, cx));
}

pub(super) fn sample_row(index: usize, samples: usize, rows: usize) -> usize {
    if samples <= 1 || rows <= 1 {
        return 0;
    }
    ((index.min(samples - 1) as u128 * (rows - 1) as u128) / (samples - 1) as u128) as usize
}

pub(super) fn text_runs(text: &Rope, range: Range<usize>, tab_width: usize) -> Vec<Range<usize>> {
    let mut runs = Vec::new();
    let mut column = 0;
    let mut start = None;
    for ch in text.slice(range).chars().take(MAX_SAMPLE_CHARS) {
        if column >= MAX_COLUMNS || ch == '\r' || ch == '\n' {
            break;
        }
        if ch.is_whitespace() {
            if let Some(start) = start.take() {
                runs.push(start..column);
            }
        } else if start.is_none() {
            start = Some(column);
        }
        column += if ch == '\t' {
            tab_width.max(1) - column % tab_width.max(1)
        } else {
            1
        };
        column = column.min(MAX_COLUMNS);
    }
    if let Some(start) = start {
        runs.push(start..column);
    }
    runs
}
