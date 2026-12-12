//! Shared commit geometry for the compact history and the full log.

use gpui_kit::{
    AnyElement, Hsla, IntoElement, PathBuilder, Point, Styled as _, canvas, point, px, rgb,
};
use pinara_core::{GitCommitInfo, GitGraphRow};

// Alternate warm and cool hues for adjacent branches and author initials.
const LANE_PALETTE: [[u32; 2]; 8] = [
    [0xB9E0FF, 0x0F3052],
    [0xFFD3B5, 0x4B2412],
    [0xE0D6FF, 0x3C2355],
    [0xC6E9BC, 0x1D341A],
    [0xF6D1E9, 0x4B1F3B],
    [0xB4E8ED, 0x0C333B],
    [0xF4E5AB, 0x3B2D08],
    [0xFFD0D2, 0x4F1F27],
];

pub fn lane_color(color_idx: u8, is_dark: bool) -> Hsla {
    let pair = LANE_PALETTE[(color_idx as usize) % LANE_PALETTE.len()];
    rgb(if is_dark { pair[0] } else { pair[1] }).into()
}

pub fn avatar_color(bucket: usize, is_dark: bool) -> Hsla {
    let pair = LANE_PALETTE[bucket % LANE_PALETTE.len()];
    rgb(if is_dark { pair[0] } else { pair[1] }).into()
}

#[derive(Debug, Clone, Copy)]
pub struct CommitGraphStyle {
    pub row_height: f32,
    pub lane_step: f32,
    pub max_lanes: usize,
    pub is_dark: bool,
    pub bg: Hsla,
}

impl CommitGraphStyle {
    fn width(self, lanes: usize) -> f32 {
        lanes.max(1).min(self.max_lanes.max(1)) as f32 * self.lane_step + 4.0
    }

    fn lane_x(self, lane: usize, lanes: usize) -> f32 {
        let lanes = lanes.max(1);
        let visible = lanes.min(self.max_lanes.max(1));
        let step = if lanes > visible {
            self.lane_step * (visible - 1) as f32 / (lanes - 1) as f32
        } else {
            self.lane_step
        };
        2.0 + self.lane_step * 0.5 + lane as f32 * step
    }
}

/// Renders one row's commit graph (`up` segments, `down` segments, and commit circle) via GPUI `canvas`.
pub fn render_commit_graph_cell(
    graph: &GitGraphRow,
    commit: &GitCommitInfo,
    focused_line: Option<u32>,
    style: CommitGraphStyle,
    fixed_lanes: usize,
) -> AnyElement {
    let width_px = style.width(fixed_lanes);
    let height_px = style.row_height;
    let graph_owned = graph.clone();
    let is_head = commit.is_head();
    let is_merge = commit.is_merge();

    canvas(
        |_bounds, _window, _cx| {},
        move |bounds, _, window, _cx| {
            let x0 = f32::from(bounds.origin.x);
            let y0 = f32::from(bounds.origin.y);
            let h = f32::from(bounds.size.height);
            let mid_y = y0 + h * 0.5;
            let lane_x = |lane: usize| x0 + style.lane_x(lane, fixed_lanes);
            let seg_color = |c: u8, line: u32| {
                let base = lane_color(c, style.is_dark);
                if focused_line.is_some_and(|fl| fl != line) {
                    base.opacity(0.45)
                } else {
                    base
                }
            };

            let draw_segment = |from_lane: usize,
                                to_lane: usize,
                                upper: bool,
                                color: Hsla,
                                window: &mut gpui_kit::Window| {
                let fx = lane_x(from_lane);
                let tx = lane_x(to_lane);
                let (top_y, bot_y) = if upper { (y0, mid_y) } else { (mid_y, y0 + h) };
                let mut builder = PathBuilder::stroke(px(1.5));
                if (fx - tx).abs() < 0.25 {
                    builder.move_to(point(px(fx), px(top_y)));
                    builder.line_to(point(px(tx), px(bot_y)));
                } else {
                    // Keep lane transitions tangent to the vertical tracks.
                    let start: Point<_> = point(px(fx), px(top_y));
                    let end: Point<_> = point(px(tx), px(bot_y));
                    let ctrl1 = point(px(fx), px(mid_y));
                    let ctrl2 = point(px(tx), px(mid_y));
                    builder.move_to(start);
                    builder.cubic_bezier_to(end, ctrl1, ctrl2);
                }
                if let Ok(path) = builder.build() {
                    window.paint_path(path, color);
                }
            };

            // Draw dimmed segments first, then active line on top.
            for pass_active in [false, true] {
                for seg in &graph_owned.up {
                    let active = focused_line.is_none_or(|fl| fl == seg.line);
                    if active == pass_active {
                        draw_segment(
                            seg.from,
                            seg.to,
                            true,
                            seg_color(seg.color, seg.line),
                            window,
                        );
                    }
                }
                for seg in &graph_owned.down {
                    let active = focused_line.is_none_or(|fl| fl == seg.line);
                    if active == pass_active {
                        draw_segment(
                            seg.from,
                            seg.to,
                            false,
                            seg_color(seg.color, seg.line),
                            window,
                        );
                    }
                }
            }

            // Draw commit node circle (HEAD = hollow ring r=3.8, normal = solid r=3.1, merge = solid r=2.6).
            let cx_pt = lane_x(graph_owned.lane);
            let dot_color = seg_color(graph_owned.color, graph_owned.line);
            let r = if is_head {
                3.8
            } else if is_merge {
                2.6
            } else {
                3.1
            };

            paint_circle_fill(
                window,
                cx_pt,
                mid_y,
                r + if is_head { 0.8 } else { 0.0 },
                dot_color,
            );
            if is_head {
                paint_circle_fill(window, cx_pt, mid_y, r - 1.1, style.bg);
            }
        },
    )
    .w(px(width_px))
    .h(px(height_px))
    .flex_shrink_0()
    .into_any_element()
}

fn paint_circle_fill(window: &mut gpui_kit::Window, cx: f32, cy: f32, r: f32, color: Hsla) {
    const SEGMENTS: usize = 16;
    let mut pts = Vec::with_capacity(SEGMENTS);
    for i in 0..SEGMENTS {
        let angle = (i as f32 / SEGMENTS as f32) * std::f32::consts::TAU;
        pts.push(point(px(cx + r * angle.cos()), px(cy + r * angle.sin())));
    }
    let mut builder = PathBuilder::fill();
    builder.add_polygon(&pts, true);
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style() -> CommitGraphStyle {
        CommitGraphStyle {
            row_height: 24.0,
            lane_step: 12.0,
            max_lanes: 10,
            is_dark: true,
            bg: rgb(0).into(),
        }
    }

    #[test]
    fn ordinary_graph_keeps_existing_coordinates() {
        let style = style();
        for lanes in 1..=10 {
            assert_eq!(style.width(lanes), lanes as f32 * 12.0 + 4.0);
            for lane in 0..lanes {
                assert_eq!(style.lane_x(lane, lanes), 8.0 + lane as f32 * 12.0);
            }
        }
    }

    #[test]
    fn wide_graph_preserves_distinct_lanes_inside_fixed_width() {
        let style = style();
        for lanes in [11, 32, 256] {
            assert_eq!(style.width(lanes), 124.0);
            for lane in 1..lanes {
                assert!(style.lane_x(lane - 1, lanes) < style.lane_x(lane, lanes));
            }
            assert_eq!(style.lane_x(0, lanes), 8.0);
            assert!((style.lane_x(lanes - 1, lanes) - 116.0).abs() < 0.001);
        }
    }
}
