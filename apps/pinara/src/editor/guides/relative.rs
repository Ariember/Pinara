use gpui_kit::base::input::{GutterColumn, InputHitArea, RopeExt as _};
use gpui_kit::component::{
    ActiveTheme as _,
    input::{EditorState, GutterStyle},
};
use gpui_kit::{
    App, Bounds, ContentMask, Pixels, Point, ShapedLine, TextAlign, TextRun, Window, point, px,
};

use super::{GuideSettings, intersect};

pub(super) fn gutter_style(enabled: bool) -> GutterStyle {
    if enabled {
        GutterStyle::default()
            .with_line_number_color(gpui_kit::transparent_black())
            .with_active_line_number_color(gpui_kit::transparent_black())
    } else {
        GutterStyle::default()
    }
}

pub(super) struct RelativePaint {
    clip: Bounds<Pixels>,
    line_height: Pixels,
    labels: Vec<(Point<Pixels>, ShapedLine)>,
}

pub(super) fn prepare(
    state: &EditorState,
    settings: &GuideSettings,
    window: &Window,
    cx: &App,
) -> Option<RelativePaint> {
    if !settings.relative_line_numbers {
        return None;
    }
    let column = number_column(state)?;
    let clip = intersect(
        column,
        Bounds::new(point(px(0.), px(0.)), window.viewport_size()),
    )?;
    let line_height = state.line_height()?;
    let cursor_row = state.text().offset_to_point(state.cursor()).row;
    let mut labels = Vec::new();
    for row in state.visible_row_range()? {
        let Some(bounds) = state.row_bounds(row) else {
            continue;
        };
        // Only the first visual row of each physical line carries a number.
        if bounds.top() + line_height <= clip.top() || bounds.top() >= clip.bottom() {
            continue;
        }
        let value = if row == cursor_row {
            row + 1
        } else {
            row.abs_diff(cursor_row)
        };
        let label = value.to_string();
        let line = window.text_system().shape_line(
            label.clone().into(),
            cx.theme().mono_font_size,
            &[TextRun {
                len: label.len(),
                font: settings.relative_font.clone(),
                color: if row == cursor_row {
                    cx.theme().foreground
                } else {
                    cx.theme().muted_foreground
                },
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
            None,
        );
        labels.push((point(column.right() - line.width, bounds.top()), line));
    }
    Some(RelativePaint {
        clip,
        line_height,
        labels,
    })
}

// shortcut: uses Pinara's default left gutter order, revisit if gutter order becomes configurable.
// Native hit testing supplies boundaries without duplicating icon or folding widths.
fn number_column(state: &EditorState) -> Option<Bounds<Pixels>> {
    let input = state.input_bounds();
    if !state.presentation().gutter_side().is_left()
        || state.line_number_width() <= px(0.)
        || input.size.height <= px(0.)
    {
        return None;
    }
    let rank = |x| match state
        .hit_test(point(x, input.center().y))
        .map(|hit| hit.area)
    {
        Some(InputHitArea::Gutter {
            column: Some(GutterColumn::Decorations | GutterColumn::Icons),
            ..
        }) => 0,
        Some(InputHitArea::Gutter {
            column: Some(GutterColumn::LineNumbers),
            ..
        }) => 1,
        _ => 2,
    };
    let boundary = |target| {
        let mut left = input.left();
        let mut right = input.left() + state.line_number_width();
        // Bisect to floating-point precision, including fractional device scaling.
        for _ in 0..64 {
            let mid = left + (right - left) / 2.;
            if mid == left || mid == right {
                break;
            }
            if rank(mid) < target {
                left = mid;
            } else {
                right = mid;
            }
        }
        right
    };
    let left = boundary(1);
    let right = boundary(2);
    (right > left && rank(left + (right - left) / 2.) == 1)
        .then(|| Bounds::from_corners(point(left, input.top()), point(right, input.bottom())))
}

impl RelativePaint {
    pub(super) fn paint(&self, window: &mut Window, cx: &mut App) {
        window.with_content_mask(Some(ContentMask { bounds: self.clip }), |window| {
            for (origin, line) in &self.labels {
                let _ = line.paint(*origin, self.line_height, TextAlign::Left, None, window, cx);
            }
        });
    }
}

#[cfg(test)]
mod tests;
