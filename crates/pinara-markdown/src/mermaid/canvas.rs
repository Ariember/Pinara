//! Low-level native GPUI 2D vector/quad/text canvas for rendered Mermaid diagrams.
//!
//! All shapes, arrows, Bézier curves, dashed lifelines, pie wedges, and CJK-safe
//! shaped text runs are emitted into a flat [`MermaidCanvas`] draw list during layout
//! and painted directly onto GPUI's GPU scene with zero WebView overhead.

use std::f32::consts::PI;

use gpui_kit::{
    App, BorderStyle, Bounds, ContentMask, Corners, Edges, FontWeight, Hsla, PathBuilder, Pixels,
    Point, ShapedLine, TextAlign, Window, point, px, quad, rgb, size, transparent_black,
};

use super::ast::{ArrowEnd, NodeShape};
use crate::text_shaper::{FontSpec, TextShaper};
use crate::theme::MermaidTheme;

/// Vector path command in canvas-local coordinates (px, top-left origin).
#[derive(Debug, Clone)]
pub enum DrawCmd {
    MoveTo(f32, f32),
    LineTo(f32, f32),
    QuadTo {
        ctrl_x: f32,
        ctrl_y: f32,
        to_x: f32,
        to_y: f32,
    },
    CubicTo {
        c1_x: f32,
        c1_y: f32,
        c2_x: f32,
        c2_y: f32,
        to_x: f32,
        to_y: f32,
    },
    Close,
}

/// GPU / PDF draw operation positioned in canvas-local coordinates.
#[derive(Clone)]
pub enum CanvasOp<L = Box<ShapedLine>> {
    Quad {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        fill: Hsla,
        border_color: Hsla,
        border_width: f32,
        corner_radius: f32,
    },
    FillPath {
        cmds: Vec<DrawCmd>,
        color: Hsla,
    },
    StrokePath {
        cmds: Vec<DrawCmd>,
        width: f32,
        color: Hsla,
        dash: Option<(f32, f32)>,
    },
    Text {
        x: f32,
        y: f32,
        shaped: L,
        line_height: f32,
    },
}

/// Measured, pre-shaped 2D diagram canvas ready for GPU or PDF painting.
#[derive(Clone)]
pub struct MermaidCanvas<L = Box<ShapedLine>> {
    pub width: f32,
    pub height: f32,
    pub ops: Vec<CanvasOp<L>>,
}

impl<L> Default for MermaidCanvas<L> {
    fn default() -> Self {
        Self {
            width: 0.0,
            height: 0.0,
            ops: Vec::new(),
        }
    }
}

/// Paints a [`MermaidCanvas`] at `bounds.origin`, clipped to `bounds`.
pub fn paint_mermaid_canvas(
    canvas: &MermaidCanvas,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);

    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        for op in &canvas.ops {
            match op {
                CanvasOp::Quad {
                    x,
                    y,
                    width,
                    height,
                    fill,
                    border_color,
                    border_width,
                    corner_radius,
                } => {
                    let b = Bounds::new(
                        point(px(ox + *x), px(oy + *y)),
                        size(px(*width), px(*height)),
                    );
                    window.paint_quad(quad(
                        b,
                        Corners::all(px(*corner_radius)),
                        *fill,
                        Edges::all(px(*border_width)),
                        *border_color,
                        BorderStyle::Solid,
                    ));
                }
                CanvasOp::FillPath { cmds, color } => {
                    let mut builder = PathBuilder::fill();
                    apply_cmds(&mut builder, cmds, ox, oy);
                    if let Ok(path) = builder.build() {
                        window.paint_path(path, *color);
                    }
                }
                CanvasOp::StrokePath {
                    cmds,
                    width,
                    color,
                    dash,
                } => {
                    let mut builder = PathBuilder::stroke(px(*width));
                    if let Some((on, off)) = dash {
                        builder = builder.dash_array(&[px(*on), px(*off)]);
                    }
                    apply_cmds(&mut builder, cmds, ox, oy);
                    if let Ok(path) = builder.build() {
                        window.paint_path(path, *color);
                    }
                }
                CanvasOp::Text {
                    x,
                    y,
                    shaped,
                    line_height,
                } => {
                    let _ = shaped.paint(
                        point(px(ox + *x), px(oy + *y)),
                        px(*line_height),
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                }
            }
        }
    });
}

fn apply_cmds(builder: &mut PathBuilder, cmds: &[DrawCmd], ox: f32, oy: f32) {
    for cmd in cmds {
        match *cmd {
            DrawCmd::MoveTo(x, y) => builder.move_to(point(px(ox + x), px(oy + y))),
            DrawCmd::LineTo(x, y) => builder.line_to(point(px(ox + x), px(oy + y))),
            DrawCmd::QuadTo {
                ctrl_x,
                ctrl_y,
                to_x,
                to_y,
            } => builder.curve_to(
                point(px(ox + to_x), px(oy + to_y)),
                point(px(ox + ctrl_x), px(oy + ctrl_y)),
            ),
            DrawCmd::CubicTo {
                c1_x,
                c1_y,
                c2_x,
                c2_y,
                to_x,
                to_y,
            } => builder.cubic_bezier_to(
                point(px(ox + to_x), px(oy + to_y)),
                point(px(ox + c1_x), px(oy + c1_y)),
                point(px(ox + c2_x), px(oy + c2_y)),
            ),
            DrawCmd::Close => builder.close(),
        }
    }
}

/// Converts a CSS `0xRRGGBB` integer to an `Hsla` color.
pub fn rgb_hex(hex: u32) -> Hsla {
    rgb(hex).into()
}

/// Picks readable foreground ink (dark or light) for a custom CSS fill hex color.
pub fn contrast_text_for_rgb(hex: u32) -> Hsla {
    let r = ((hex >> 16) & 0xFF) as f32;
    let g = ((hex >> 8) & 0xFF) as f32;
    let b = (hex & 0xFF) as f32;
    let luminance = 0.299 * r + 0.587 * g + 0.114 * b;
    if luminance > 152.0 {
        rgb(0x181C24).into()
    } else {
        rgb(0xF8FAFC).into()
    }
}

/// A single shaped text line paired with its measured logical-px width.
#[derive(Clone)]
pub struct MeasuredLine<L = Box<ShapedLine>> {
    pub shaped: L,
    pub width: f32,
}

/// Shapes a single line of text via the shared [`TextShaper`] backend (exact CJK + Latin metrics).
#[allow(clippy::too_many_arguments)]
pub fn shape_line<S: TextShaper + ?Sized>(
    text: &str,
    font_size: f32,
    weight: FontWeight,
    italic: bool,
    mono: bool,
    color: Hsla,
    theme: &MermaidTheme,
    shaper: &S,
) -> MeasuredLine<S::Line> {
    let family = if mono {
        theme.mono_font_family.clone()
    } else {
        theme.font_family.clone()
    };
    let font = FontSpec {
        family,
        fallbacks: vec![
            "Segoe UI".to_string(),
            "Microsoft YaHei UI".to_string(),
            "Segoe UI Symbol".to_string(),
        ],
        weight,
        italic,
    };
    let display = if text.is_empty() { " " } else { text };
    let shaped = shaper.shape_single(display, font, font_size, color);
    let width = shaper.metrics(&shaped).width;
    MeasuredLine { shaped, width }
}

/// Measured multi-line text block ready to be centered inside any node or pill.
pub struct MeasuredTextBlock<L = Box<ShapedLine>> {
    pub lines: Vec<MeasuredLine<L>>,
    pub width: f32,
    pub height: f32,
    pub line_height: f32,
}

/// Splits explicit `\n` lines and softly wraps overly long lines to `max_width` (CJK-aware),
/// shaping each resulting visual line once.
#[allow(clippy::too_many_arguments)]
pub fn measure_text_block<S: TextShaper + ?Sized>(
    text: &str,
    font_size: f32,
    max_width: f32,
    weight: FontWeight,
    italic: bool,
    mono: bool,
    color: Hsla,
    theme: &MermaidTheme,
    shaper: &S,
) -> MeasuredTextBlock<S::Line> {
    let line_height = (font_size * 1.38).ceil();
    let mut shaped_lines = Vec::new();

    for raw_line in text.split('\n') {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let whole = shape_line(
            trimmed, font_size, weight, italic, mono, color, theme, shaper,
        );
        if whole.width <= max_width || max_width <= 40.0 {
            shaped_lines.push(whole);
        } else {
            // Greedy wrap on spaces or CJK character boundaries
            for wrapped in wrap_line_greedy(trimmed, max_width, font_size) {
                shaped_lines.push(shape_line(
                    &wrapped, font_size, weight, italic, mono, color, theme, shaper,
                ));
            }
        }
    }

    if shaped_lines.is_empty() {
        shaped_lines.push(shape_line(
            "", font_size, weight, italic, mono, color, theme, shaper,
        ));
    }

    let width = shaped_lines.iter().map(|l| l.width).fold(0.0f32, f32::max);
    let height = shaped_lines.len() as f32 * line_height;

    MeasuredTextBlock {
        lines: shaped_lines,
        width,
        height,
        line_height,
    }
}

/// Fast approximate CJK/Latin greedy wrapper used only when a line exceeds `max_width`.
fn wrap_line_greedy(line: &str, max_width: f32, font_size: f32) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_w = 0.0f32;

    // Tokenize into words (Latin/digits) or single CJK chars / punctuation
    let mut tokens: Vec<String> = Vec::new();
    let mut word = String::new();
    for ch in line.chars() {
        if is_cjk(ch) {
            if !word.is_empty() {
                tokens.push(std::mem::take(&mut word));
            }
            tokens.push(ch.to_string());
        } else if ch.is_whitespace() {
            if !word.is_empty() {
                tokens.push(std::mem::take(&mut word));
            }
            if tokens.last().is_none_or(|t| t != " ") {
                tokens.push(" ".to_string());
            }
        } else {
            word.push(ch);
        }
    }
    if !word.is_empty() {
        tokens.push(word);
    }

    for tok in tokens {
        let tok_w: f32 = tok
            .chars()
            .map(|c| {
                if is_cjk(c) {
                    font_size * 1.02
                } else if c == ' ' {
                    font_size * 0.30
                } else {
                    font_size * 0.56
                }
            })
            .sum();

        if !cur.is_empty() && cur_w + tok_w > max_width {
            let trimmed = cur.trim().to_string();
            if !trimmed.is_empty() {
                out.push(trimmed);
            }
            cur.clear();
            cur_w = 0.0;
            if tok == " " {
                continue;
            }
        }
        cur.push_str(&tok);
        cur_w += tok_w;
    }

    let tail = cur.trim().to_string();
    if !tail.is_empty() {
        out.push(tail);
    }
    if out.is_empty() {
        out.push(line.to_string());
    }
    out
}

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFFEF
    )
}

/// Emits centered text ops for a [`MeasuredTextBlock`] inside box `(x, y, w, h)`.
pub fn emit_centered_text<L>(
    ops: &mut Vec<CanvasOp<L>>,
    block: MeasuredTextBlock<L>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) {
    let start_y = y + (h - block.height) * 0.5;
    for (idx, line) in block.lines.into_iter().enumerate() {
        let lx = x + (w - line.width) * 0.5;
        let ly = start_y + idx as f32 * block.line_height;
        ops.push(CanvasOp::Text {
            x: lx,
            y: ly,
            shaped: line.shaped,
            line_height: block.line_height,
        });
    }
}

/// Emits left-aligned text ops for a [`MeasuredTextBlock`] starting at `(x, y)`.
pub fn emit_left_text<L>(ops: &mut Vec<CanvasOp<L>>, block: MeasuredTextBlock<L>, x: f32, y: f32) {
    for (idx, line) in block.lines.into_iter().enumerate() {
        ops.push(CanvasOp::Text {
            x,
            y: y + idx as f32 * block.line_height,
            shaped: line.shaped,
            line_height: block.line_height,
        });
    }
}

/// Draws any of Mermaid's 14 flowchart/mindmap node shapes cleanly into `ops`.
#[allow(clippy::too_many_arguments)]
pub fn emit_node_shape<L>(
    ops: &mut Vec<CanvasOp<L>>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    shape: NodeShape,
    fill: Hsla,
    border: Hsla,
    stroke_w: f32,
    scale: f32,
) {
    match shape {
        NodeShape::Rect => {
            ops.push(CanvasOp::Quad {
                x,
                y,
                width: w,
                height: h,
                fill,
                border_color: border,
                border_width: stroke_w,
                corner_radius: 6.0 * scale,
            });
        }
        NodeShape::Rounded => {
            ops.push(CanvasOp::Quad {
                x,
                y,
                width: w,
                height: h,
                fill,
                border_color: border,
                border_width: stroke_w,
                corner_radius: (13.0 * scale).min(h * 0.48),
            });
        }
        NodeShape::Stadium => {
            ops.push(CanvasOp::Quad {
                x,
                y,
                width: w,
                height: h,
                fill,
                border_color: border,
                border_width: stroke_w,
                corner_radius: h * 0.5,
            });
        }
        NodeShape::Subroutine => {
            let r = 5.0 * scale;
            ops.push(CanvasOp::Quad {
                x,
                y,
                width: w,
                height: h,
                fill,
                border_color: border,
                border_width: stroke_w,
                corner_radius: r,
            });
            let inset = (9.0 * scale).min(w * 0.2);
            ops.push(CanvasOp::StrokePath {
                cmds: vec![
                    DrawCmd::MoveTo(x + inset, y + stroke_w),
                    DrawCmd::LineTo(x + inset, y + h - stroke_w),
                    DrawCmd::MoveTo(x + w - inset, y + stroke_w),
                    DrawCmd::LineTo(x + w - inset, y + h - stroke_w),
                ],
                width: stroke_w,
                color: border,
                dash: None,
            });
        }
        NodeShape::Circle => {
            let r = w.min(h) * 0.5;
            ops.push(CanvasOp::Quad {
                x,
                y,
                width: w,
                height: h,
                fill,
                border_color: border,
                border_width: stroke_w,
                corner_radius: r,
            });
        }
        NodeShape::DoubleCircle => {
            let r = w.min(h) * 0.5;
            ops.push(CanvasOp::Quad {
                x,
                y,
                width: w,
                height: h,
                fill,
                border_color: border,
                border_width: stroke_w,
                corner_radius: r,
            });
            let gap = 4.0 * scale;
            if w > gap * 3.0 && h > gap * 3.0 {
                ops.push(CanvasOp::Quad {
                    x: x + gap,
                    y: y + gap,
                    width: w - gap * 2.0,
                    height: h - gap * 2.0,
                    fill: transparent_black(),
                    border_color: border,
                    border_width: stroke_w * 0.85,
                    corner_radius: (r - gap).max(1.0),
                });
            }
        }
        NodeShape::Cylinder => {
            let cap_ry = (7.5 * scale).min(h * 0.22);
            let top_cy = y + cap_ry;
            let bot_cy = y + h - cap_ry;
            let cx = x + w * 0.5;
            let rx = w * 0.5;
            let k = 0.552_284_8; // cubic Bézier ellipse factor

            // Filled cylinder silhouette
            let fill_cmds = vec![
                DrawCmd::MoveTo(x, top_cy),
                DrawCmd::CubicTo {
                    c1_x: x,
                    c1_y: top_cy - cap_ry * k,
                    c2_x: cx - rx * k,
                    c2_y: y,
                    to_x: cx,
                    to_y: y,
                },
                DrawCmd::CubicTo {
                    c1_x: cx + rx * k,
                    c1_y: y,
                    c2_x: x + w,
                    c2_y: top_cy - cap_ry * k,
                    to_x: x + w,
                    to_y: top_cy,
                },
                DrawCmd::LineTo(x + w, bot_cy),
                DrawCmd::CubicTo {
                    c1_x: x + w,
                    c1_y: bot_cy + cap_ry * k,
                    c2_x: cx + rx * k,
                    c2_y: y + h,
                    to_x: cx,
                    to_y: y + h,
                },
                DrawCmd::CubicTo {
                    c1_x: cx - rx * k,
                    c1_y: y + h,
                    c2_x: x,
                    c2_y: bot_cy + cap_ry * k,
                    to_x: x,
                    to_y: bot_cy,
                },
                DrawCmd::Close,
            ];
            ops.push(CanvasOp::FillPath {
                cmds: fill_cmds.clone(),
                color: fill,
            });
            // Outer stroke
            ops.push(CanvasOp::StrokePath {
                cmds: fill_cmds,
                width: stroke_w,
                color: border,
                dash: None,
            });
            // Top rim lower half-ellipse
            let rim_cmds = vec![
                DrawCmd::MoveTo(x, top_cy),
                DrawCmd::CubicTo {
                    c1_x: x,
                    c1_y: top_cy + cap_ry * k,
                    c2_x: cx - rx * k,
                    c2_y: top_cy + cap_ry,
                    to_x: cx,
                    to_y: top_cy + cap_ry,
                },
                DrawCmd::CubicTo {
                    c1_x: cx + rx * k,
                    c1_y: top_cy + cap_ry,
                    c2_x: x + w,
                    c2_y: top_cy + cap_ry * k,
                    to_x: x + w,
                    to_y: top_cy,
                },
            ];
            ops.push(CanvasOp::StrokePath {
                cmds: rim_cmds,
                width: stroke_w,
                color: border,
                dash: None,
            });
        }
        NodeShape::Diamond => {
            let cx = x + w * 0.5;
            let cy = y + h * 0.5;
            emit_polygon(
                ops,
                &[(cx, y), (x + w, cy), (cx, y + h), (x, cy)],
                fill,
                border,
                stroke_w,
            );
        }
        NodeShape::Hexagon => {
            let cy = y + h * 0.5;
            let dx = (14.0 * scale).min(w * 0.22);
            emit_polygon(
                ops,
                &[
                    (x + dx, y),
                    (x + w - dx, y),
                    (x + w, cy),
                    (x + w - dx, y + h),
                    (x + dx, y + h),
                    (x, cy),
                ],
                fill,
                border,
                stroke_w,
            );
        }
        NodeShape::Asymmetric => {
            let cy = y + h * 0.5;
            let notch = (12.0 * scale).min(w * 0.18);
            emit_polygon(
                ops,
                &[
                    (x, y),
                    (x + w, y),
                    (x + w, y + h),
                    (x, y + h),
                    (x + notch, cy),
                ],
                fill,
                border,
                stroke_w,
            );
        }
        NodeShape::Parallelogram => {
            let skew = (12.0 * scale).min(w * 0.2);
            emit_polygon(
                ops,
                &[(x + skew, y), (x + w, y), (x + w - skew, y + h), (x, y + h)],
                fill,
                border,
                stroke_w,
            );
        }
        NodeShape::ParallelogramAlt => {
            let skew = (12.0 * scale).min(w * 0.2);
            emit_polygon(
                ops,
                &[(x, y), (x + w - skew, y), (x + w, y + h), (x + skew, y + h)],
                fill,
                border,
                stroke_w,
            );
        }
        NodeShape::Trapezoid => {
            let skew = (12.0 * scale).min(w * 0.2);
            emit_polygon(
                ops,
                &[(x + skew, y), (x + w - skew, y), (x + w, y + h), (x, y + h)],
                fill,
                border,
                stroke_w,
            );
        }
        NodeShape::TrapezoidAlt => {
            let skew = (12.0 * scale).min(w * 0.2);
            emit_polygon(
                ops,
                &[(x, y), (x + w, y), (x + w - skew, y + h), (x + skew, y + h)],
                fill,
                border,
                stroke_w,
            );
        }
    }
}

pub fn emit_polygon<L>(
    ops: &mut Vec<CanvasOp<L>>,
    pts: &[(f32, f32)],
    fill: Hsla,
    border: Hsla,
    stroke_w: f32,
) {
    if pts.len() < 3 {
        return;
    }
    let mut cmds = Vec::with_capacity(pts.len() + 1);
    cmds.push(DrawCmd::MoveTo(pts[0].0, pts[0].1));
    for &(px, py) in &pts[1..] {
        cmds.push(DrawCmd::LineTo(px, py));
    }
    cmds.push(DrawCmd::Close);
    ops.push(CanvasOp::FillPath {
        cmds: cmds.clone(),
        color: fill,
    });
    if stroke_w > 0.0 {
        ops.push(CanvasOp::StrokePath {
            cmds,
            width: stroke_w,
            color: border,
            dash: None,
        });
    }
}

/// Computes the intersection point of a ray from box center `(cx, cy)` toward `(tx, ty)`
/// with the outer perimeter of `shape`.
pub fn clip_ray_to_shape(
    cx: f32,
    cy: f32,
    w: f32,
    h: f32,
    shape: NodeShape,
    tx: f32,
    ty: f32,
) -> (f32, f32) {
    let dx = tx - cx;
    let dy = ty - cy;
    let dist = (dx * dx + dy * dy).sqrt();
    if dist < 1e-4 {
        return (cx, cy);
    }
    let ux = dx / dist;
    let uy = dy / dist;
    let hw = (w * 0.5).max(1.0);
    let hh = (h * 0.5).max(1.0);

    match shape {
        NodeShape::Circle | NodeShape::DoubleCircle => {
            // Ellipse boundary: (t*ux/hw)^2 + (t*uy/hh)^2 = 1
            let denom = ((ux / hw).powi(2) + (uy / hh).powi(2)).sqrt().max(1e-4);
            let t = 1.0 / denom;
            (cx + ux * t, cy + uy * t)
        }
        NodeShape::Diamond => {
            // |t*ux|/hw + |t*uy|/hh = 1
            let denom = (ux.abs() / hw + uy.abs() / hh).max(1e-4);
            let t = 1.0 / denom;
            (cx + ux * t, cy + uy * t)
        }
        _ => {
            let tx_hit = if ux.abs() > 1e-5 {
                hw / ux.abs()
            } else {
                f32::INFINITY
            };
            let ty_hit = if uy.abs() > 1e-5 {
                hh / uy.abs()
            } else {
                f32::INFINITY
            };
            let t = tx_hit.min(ty_hit);
            (cx + ux * t, cy + uy * t)
        }
    }
}

/// Evaluates a cubic Bézier curve at parameter `t` in `[0, 1]`.
pub fn eval_cubic(
    p0: (f32, f32),
    c1: (f32, f32),
    c2: (f32, f32),
    p3: (f32, f32),
    t: f32,
) -> (f32, f32) {
    let u = 1.0 - t;
    let tt = t * t;
    let uu = u * u;
    let uuu = uu * u;
    let ttt = tt * t;
    let x = uuu * p0.0 + 3.0 * uu * t * c1.0 + 3.0 * u * tt * c2.0 + ttt * p3.0;
    let y = uuu * p0.1 + 3.0 * uu * t * c1.1 + 3.0 * u * tt * c2.1 + ttt * p3.1;
    (x, y)
}

/// Draws an arrowhead / UML / ER marker whose tip sits at `(tip_x, tip_y)` pointing along `(dir_x, dir_y)`.
#[allow(clippy::too_many_arguments)]
pub fn emit_arrow_marker<L>(
    ops: &mut Vec<CanvasOp<L>>,
    tip_x: f32,
    tip_y: f32,
    dir_x: f32,
    dir_y: f32,
    kind: ArrowEnd,
    color: Hsla,
    canvas_bg: Hsla,
    scale: f32,
) {
    if kind == ArrowEnd::None {
        return;
    }
    let len = (dir_x * dir_x + dir_y * dir_y).sqrt();
    if len < 1e-4 {
        return;
    }
    let ux = dir_x / len;
    let uy = dir_y / len;
    let px_n = -uy;
    let py_n = ux;

    match kind {
        ArrowEnd::None => {}
        ArrowEnd::Arrow => {
            let h = 9.0 * scale;
            let w = 4.2 * scale;
            let bx = tip_x - ux * h;
            let by = tip_y - uy * h;
            let notch_x = tip_x - ux * (h * 0.78);
            let notch_y = tip_y - uy * (h * 0.78);
            let pts = [
                (tip_x, tip_y),
                (bx + px_n * w, by + py_n * w),
                (notch_x, notch_y),
                (bx - px_n * w, by - py_n * w),
            ];
            emit_polygon(ops, &pts, color, color, 0.0);
        }
        ArrowEnd::OpenArrow => {
            let h = 8.5 * scale;
            let w = 4.4 * scale;
            let bx = tip_x - ux * h;
            let by = tip_y - uy * h;
            ops.push(CanvasOp::StrokePath {
                cmds: vec![
                    DrawCmd::MoveTo(bx + px_n * w, by + py_n * w),
                    DrawCmd::LineTo(tip_x, tip_y),
                    DrawCmd::LineTo(bx - px_n * w, by - py_n * w),
                ],
                width: 1.55 * scale,
                color,
                dash: None,
            });
        }
        ArrowEnd::Circle => {
            let r = 4.0 * scale;
            let cx = tip_x - ux * r;
            let cy = tip_y - uy * r;
            ops.push(CanvasOp::Quad {
                x: cx - r,
                y: cy - r,
                width: r * 2.0,
                height: r * 2.0,
                fill: canvas_bg,
                border_color: color,
                border_width: 1.5 * scale,
                corner_radius: r,
            });
        }
        ArrowEnd::Cross => {
            let r = 4.5 * scale;
            let cx = tip_x - ux * (5.0 * scale);
            let cy = tip_y - uy * (5.0 * scale);
            let a1x = cx + (ux + px_n) * r * 0.75;
            let a1y = cy + (uy + py_n) * r * 0.75;
            let a2x = cx - (ux + px_n) * r * 0.75;
            let a2y = cy - (uy + py_n) * r * 0.75;
            let b1x = cx + (ux - px_n) * r * 0.75;
            let b1y = cy + (uy - py_n) * r * 0.75;
            let b2x = cx - (ux - px_n) * r * 0.75;
            let b2y = cy - (uy - py_n) * r * 0.75;
            ops.push(CanvasOp::StrokePath {
                cmds: vec![
                    DrawCmd::MoveTo(a1x, a1y),
                    DrawCmd::LineTo(a2x, a2y),
                    DrawCmd::MoveTo(b1x, b1y),
                    DrawCmd::LineTo(b2x, b2y),
                ],
                width: 1.7 * scale,
                color,
                dash: None,
            });
        }
        ArrowEnd::HollowTriangle => {
            let h = 10.5 * scale;
            let w = 5.5 * scale;
            let bx = tip_x - ux * h;
            let by = tip_y - uy * h;
            let pts = [
                (tip_x, tip_y),
                (bx + px_n * w, by + py_n * w),
                (bx - px_n * w, by - py_n * w),
            ];
            emit_polygon(ops, &pts, canvas_bg, color, 1.5 * scale);
        }
        ArrowEnd::FilledDiamond | ArrowEnd::HollowDiamond => {
            let h = 11.5 * scale;
            let w = 4.5 * scale;
            let mx = tip_x - ux * (h * 0.5);
            let my = tip_y - uy * (h * 0.5);
            let bx = tip_x - ux * h;
            let by = tip_y - uy * h;
            let pts = [
                (tip_x, tip_y),
                (mx + px_n * w, my + py_n * w),
                (bx, by),
                (mx - px_n * w, my - py_n * w),
            ];
            let fill = if kind == ArrowEnd::FilledDiamond {
                color
            } else {
                canvas_bg
            };
            emit_polygon(ops, &pts, fill, color, 1.45 * scale);
        }
        ArrowEnd::CrowOne
        | ArrowEnd::CrowZeroOrOne
        | ArrowEnd::CrowMany
        | ArrowEnd::CrowOneOrMore => {
            let d1 = 6.0 * scale;
            let d2 = 12.0 * scale;
            let w = 5.5 * scale;
            let mut cmds = Vec::new();
            match kind {
                ArrowEnd::CrowOne => {
                    for d in [d1, d2] {
                        let cx = tip_x - ux * d;
                        let cy = tip_y - uy * d;
                        cmds.push(DrawCmd::MoveTo(cx + px_n * w, cy + py_n * w));
                        cmds.push(DrawCmd::LineTo(cx - px_n * w, cy - py_n * w));
                    }
                }
                ArrowEnd::CrowZeroOrOne => {
                    let cx = tip_x - ux * d1;
                    let cy = tip_y - uy * d1;
                    cmds.push(DrawCmd::MoveTo(cx + px_n * w, cy + py_n * w));
                    cmds.push(DrawCmd::LineTo(cx - px_n * w, cy - py_n * w));
                    let r = 3.6 * scale;
                    let ox = tip_x - ux * (d2 + 1.5 * scale);
                    let oy = tip_y - uy * (d2 + 1.5 * scale);
                    ops.push(CanvasOp::Quad {
                        x: ox - r,
                        y: oy - r,
                        width: r * 2.0,
                        height: r * 2.0,
                        fill: canvas_bg,
                        border_color: color,
                        border_width: 1.45 * scale,
                        corner_radius: r,
                    });
                }
                ArrowEnd::CrowMany => {
                    // Crow's foot fork at tip + circle behind
                    let fx = tip_x - ux * d2;
                    let fy = tip_y - uy * d2;
                    cmds.push(DrawCmd::MoveTo(fx, fy));
                    cmds.push(DrawCmd::LineTo(tip_x + px_n * w, tip_y + py_n * w));
                    cmds.push(DrawCmd::MoveTo(fx, fy));
                    cmds.push(DrawCmd::LineTo(tip_x - px_n * w, tip_y - py_n * w));
                    let r = 3.5 * scale;
                    let ox = tip_x - ux * (d2 + 4.0 * scale);
                    let oy = tip_y - uy * (d2 + 4.0 * scale);
                    ops.push(CanvasOp::Quad {
                        x: ox - r,
                        y: oy - r,
                        width: r * 2.0,
                        height: r * 2.0,
                        fill: canvas_bg,
                        border_color: color,
                        border_width: 1.45 * scale,
                        corner_radius: r,
                    });
                }
                ArrowEnd::CrowOneOrMore => {
                    let fx = tip_x - ux * d2;
                    let fy = tip_y - uy * d2;
                    cmds.push(DrawCmd::MoveTo(fx, fy));
                    cmds.push(DrawCmd::LineTo(tip_x + px_n * w, tip_y + py_n * w));
                    cmds.push(DrawCmd::MoveTo(fx, fy));
                    cmds.push(DrawCmd::LineTo(tip_x - px_n * w, tip_y - py_n * w));
                    cmds.push(DrawCmd::MoveTo(fx + px_n * w, fy + py_n * w));
                    cmds.push(DrawCmd::LineTo(fx - px_n * w, fy - py_n * w));
                }
                _ => {}
            }
            if !cmds.is_empty() {
                ops.push(CanvasOp::StrokePath {
                    cmds,
                    width: 1.45 * scale,
                    color,
                    dash: None,
                });
            }
        }
    }
}

/// Emits a rounded pill edge label centered at `(mx, my)`.
pub fn emit_edge_label<S: TextShaper + ?Sized>(
    ops: &mut Vec<CanvasOp<S::Line>>,
    mx: f32,
    my: f32,
    label: &str,
    theme: &MermaidTheme,
    scale: f32,
    shaper: &S,
) {
    let font_size = 11.2 * scale;
    let tb = measure_text_block(
        label,
        font_size,
        170.0 * scale,
        FontWeight::NORMAL,
        false,
        false,
        theme.edge_label_text,
        theme,
        shaper,
    );
    let pad_x = 7.0 * scale;
    let pad_y = 2.5 * scale;
    let bw = tb.width + pad_x * 2.0;
    let bh = tb.height + pad_y * 2.0;
    let bx = mx - bw * 0.5;
    let by = my - bh * 0.5;
    ops.push(CanvasOp::Quad {
        x: bx,
        y: by,
        width: bw,
        height: bh,
        fill: theme.edge_label_bg,
        border_color: theme.edge_label_border,
        border_width: 1.0,
        corner_radius: 5.0 * scale,
    });
    emit_centered_text(ops, tb, bx, by, bw, bh);
}

/// Draws a crisp stick-figure vector icon for Sequence `actor` participants.
pub fn emit_actor_figure<L>(
    ops: &mut Vec<CanvasOp<L>>,
    cx: f32,
    top_y: f32,
    scale: f32,
    color: Hsla,
    fill: Hsla,
) {
    let head_r = 6.5 * scale;
    let head_cy = top_y + head_r;
    ops.push(CanvasOp::Quad {
        x: cx - head_r,
        y: top_y,
        width: head_r * 2.0,
        height: head_r * 2.0,
        fill,
        border_color: color,
        border_width: 1.55 * scale,
        corner_radius: head_r,
    });
    let neck_y = head_cy + head_r;
    let shoulder_y = neck_y + 4.0 * scale;
    let hip_y = neck_y + 13.0 * scale;
    let foot_y = neck_y + 21.0 * scale;
    let arm_w = 10.0 * scale;
    let leg_w = 7.5 * scale;
    ops.push(CanvasOp::StrokePath {
        cmds: vec![
            // Torso
            DrawCmd::MoveTo(cx, neck_y),
            DrawCmd::LineTo(cx, hip_y),
            // Arms
            DrawCmd::MoveTo(cx - arm_w, shoulder_y),
            DrawCmd::LineTo(cx + arm_w, shoulder_y),
            // Legs
            DrawCmd::MoveTo(cx, hip_y),
            DrawCmd::LineTo(cx - leg_w, foot_y),
            DrawCmd::MoveTo(cx, hip_y),
            DrawCmd::LineTo(cx + leg_w, foot_y),
        ],
        width: 1.55 * scale,
        color,
        dash: None,
    });
}

/// Draws a smooth tessellated circular pie wedge from `start_rad` to `end_rad`.
#[allow(clippy::too_many_arguments)]
pub fn emit_pie_wedge<L>(
    ops: &mut Vec<CanvasOp<L>>,
    cx: f32,
    cy: f32,
    radius: f32,
    start_rad: f32,
    end_rad: f32,
    fill: Hsla,
    separator_color: Hsla,
    scale: f32,
) {
    let sweep = (end_rad - start_rad).abs();
    if sweep < 1e-4 {
        return;
    }
    if sweep >= 2.0 * PI - 1e-3 {
        // Full circle single slice
        ops.push(CanvasOp::Quad {
            x: cx - radius,
            y: cy - radius,
            width: radius * 2.0,
            height: radius * 2.0,
            fill,
            border_color: separator_color,
            border_width: 1.5 * scale,
            corner_radius: radius,
        });
        return;
    }

    let steps = ((sweep / (PI / 36.0)).ceil() as usize).clamp(4, 128);
    let mut cmds = Vec::with_capacity(steps + 3);
    cmds.push(DrawCmd::MoveTo(cx, cy));
    for i in 0..=steps {
        let angle = start_rad + (end_rad - start_rad) * (i as f32 / steps as f32);
        cmds.push(DrawCmd::LineTo(
            cx + radius * angle.cos(),
            cy + radius * angle.sin(),
        ));
    }
    cmds.push(DrawCmd::Close);
    ops.push(CanvasOp::FillPath { cmds, color: fill });

    // Stroke only the two radial spokes (not the outer circumference) for a crisp rimless pie
    ops.push(CanvasOp::StrokePath {
        cmds: vec![
            DrawCmd::MoveTo(cx, cy),
            DrawCmd::LineTo(cx + radius * start_rad.cos(), cy + radius * start_rad.sin()),
            DrawCmd::MoveTo(cx, cy),
            DrawCmd::LineTo(cx + radius * end_rad.cos(), cy + radius * end_rad.sin()),
        ],
        width: 1.6 * scale,
        color: separator_color,
        dash: None,
    });
}

/// Helper to return a GPUI `Point<Pixels>` (keeps unused import warnings away if needed).
#[allow(dead_code)]
fn _pt(x: f32, y: f32) -> Point<Pixels> {
    point(px(x), px(y))
}
