//! TeX-inspired box-and-glue layout and native GPUI painter for [`MathNode`].
//!
//! Every expression measures into a [`MathBox`] carrying exact `(width, ascent, descent)`
//! relative to the mathematical baseline (`y = 0`), plus a flat list of pre-shaped GPU
//! drawing primitives (`ShapedLine`, GPU quads, and vector strokes).

use gpui_kit::{
    App, BorderStyle, Bounds, Corners, Edges, FontWeight, Hsla, PathBuilder, Pixels, ShapedLine,
    TextAlign, Window, point, px, quad, size,
};

use super::ast::{
    AccentKind, Delimiter, FracStyle, LimitsMode, MathFontVariant, MathNode, MatrixKind, OpKind,
    StyleOverride,
};
use super::symbols::{to_blackboard_bold, to_calligraphic};
use crate::text_shaper::{FontSpec, GpuiTextShaper, TextShaper};
use crate::theme::MathTheme;

/// TeX math rendering style hierarchy (*The TeXbook* Chapter 17).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MathStyle {
    Display,
    Text,
    Script,
    ScriptScript,
}

impl MathStyle {
    pub fn font_scale(self) -> f32 {
        match self {
            Self::Display => 1.0,
            Self::Text => 1.0,
            Self::Script => 0.72,
            Self::ScriptScript => 0.58,
        }
    }

    pub fn script_style(self) -> Self {
        match self {
            Self::Display | Self::Text => Self::Script,
            Self::Script | Self::ScriptScript => Self::ScriptScript,
        }
    }

    pub fn frac_child_style(self) -> Self {
        match self {
            Self::Display => Self::Text,
            Self::Text => Self::Script,
            Self::Script | Self::ScriptScript => Self::ScriptScript,
        }
    }
}

/// A vector path command relative to the box origin `(0, baseline_y = 0)`.
#[derive(Debug, Clone)]
pub enum PathCmd {
    MoveTo(f32, f32),
    LineTo(f32, f32),
    QuadTo {
        to_x: f32,
        to_y: f32,
        ctrl_x: f32,
        ctrl_y: f32,
    },
}

/// Low-level GPU draw primitive positioned relative to a [`MathBox`] baseline origin `(0, 0)`.
/// Positive `y` goes downward (below baseline); negative `y` goes upward (above baseline).
#[derive(Clone)]
pub enum MathDrawOp<L = Box<ShapedLine>> {
    /// Pre-shaped text run; `baseline_y` is the Y coordinate of the glyph baseline.
    Glyph { x: f32, baseline_y: f32, shaped: L },
    /// Crisp rectangle (fraction bar, overline, underline, `\boxed{...}` border).
    Rect {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        fill: Option<Hsla>,
        border_color: Option<Hsla>,
        border_width: f32,
        corner_radius: f32,
    },
    /// Vector stroke path (radical sign `√`, stretchy parentheses, braces, arrows).
    Stroke {
        cmds: Vec<PathCmd>,
        width: f32,
        color: Hsla,
    },
}

/// Measured mathematical box with baseline-relative geometry and pre-shaped draw list.
#[derive(Clone)]
pub struct MathBox<L = Box<ShapedLine>> {
    /// Total horizontal advance width (px).
    pub width: f32,
    /// Height above the baseline (positive px).
    pub ascent: f32,
    /// Depth below the baseline (positive px).
    pub descent: f32,
    /// Optional trailing italic overhang to tighten superscript spacing.
    pub italic_correction: f32,
    /// Positioned draw operations relative to `(0.0, baseline = 0.0)`.
    pub ops: Vec<MathDrawOp<L>>,
}

impl<L> Default for MathBox<L> {
    fn default() -> Self {
        Self {
            width: 0.0,
            ascent: 0.0,
            descent: 0.0,
            italic_correction: 0.0,
            ops: Vec::new(),
        }
    }
}

impl<L> MathBox<L> {
    pub fn total_height(&self) -> f32 {
        self.ascent + self.descent
    }

    /// Translates every primitive in this box by `(dx, dy)` and pushes them into `out`.
    fn append_translated(self, dx: f32, dy: f32, out: &mut Vec<MathDrawOp<L>>) {
        for op in self.ops {
            match op {
                MathDrawOp::Glyph {
                    x,
                    baseline_y,
                    shaped,
                } => out.push(MathDrawOp::Glyph {
                    x: x + dx,
                    baseline_y: baseline_y + dy,
                    shaped,
                }),
                MathDrawOp::Rect {
                    x,
                    y,
                    width,
                    height,
                    fill,
                    border_color,
                    border_width,
                    corner_radius,
                } => out.push(MathDrawOp::Rect {
                    x: x + dx,
                    y: y + dy,
                    width,
                    height,
                    fill,
                    border_color,
                    border_width,
                    corner_radius,
                }),
                MathDrawOp::Stroke {
                    mut cmds,
                    width,
                    color,
                } => {
                    for cmd in &mut cmds {
                        match cmd {
                            PathCmd::MoveTo(x, y) | PathCmd::LineTo(x, y) => {
                                *x += dx;
                                *y += dy;
                            }
                            PathCmd::QuadTo {
                                to_x,
                                to_y,
                                ctrl_x,
                                ctrl_y,
                            } => {
                                *to_x += dx;
                                *to_y += dy;
                                *ctrl_x += dx;
                                *ctrl_y += dy;
                            }
                        }
                    }
                    out.push(MathDrawOp::Stroke { cmds, width, color });
                }
            }
        }
    }
}

/// Paints a measured [`MathBox`] with its baseline at `(origin_x, baseline_y)`.
pub fn paint_math_box(
    math_box: &MathBox,
    origin_x: Pixels,
    baseline_y: Pixels,
    window: &mut Window,
    cx: &mut App,
) {
    let ox = f32::from(origin_x);
    let by = f32::from(baseline_y);

    for op in &math_box.ops {
        match op {
            MathDrawOp::Glyph {
                x,
                baseline_y: dy,
                shaped,
            } => {
                let line_height = shaped.ascent + shaped.descent;
                let paint_origin = point(px(ox + *x), px(by + *dy) - shaped.ascent);
                let _ = shaped.paint(paint_origin, line_height, TextAlign::Left, None, window, cx);
            }
            MathDrawOp::Rect {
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
                    point(px(ox + *x), px(by + *y)),
                    size(px(*width), px(*height)),
                );
                let bg = fill.unwrap_or_else(gpui_kit::transparent_black);
                let bc = border_color.unwrap_or_else(gpui_kit::transparent_black);
                window.paint_quad(quad(
                    b,
                    Corners::all(px(*corner_radius)),
                    bg,
                    Edges::all(px(*border_width)),
                    bc,
                    BorderStyle::Solid,
                ));
            }
            MathDrawOp::Stroke { cmds, width, color } => {
                let mut builder = PathBuilder::stroke(px(*width));
                for cmd in cmds {
                    match *cmd {
                        PathCmd::MoveTo(x, y) => {
                            builder.move_to(point(px(ox + x), px(by + y)));
                        }
                        PathCmd::LineTo(x, y) => {
                            builder.line_to(point(px(ox + x), px(by + y)));
                        }
                        PathCmd::QuadTo {
                            to_x,
                            to_y,
                            ctrl_x,
                            ctrl_y,
                        } => {
                            builder.curve_to(
                                point(px(ox + to_x), px(by + to_y)),
                                point(px(ox + ctrl_x), px(by + ctrl_y)),
                            );
                        }
                    }
                }
                if let Ok(path) = builder.build() {
                    window.paint_path(path, *color);
                }
            }
        }
    }
}

/// Lays out a parsed [`MathNode`] into a pre-shaped [`MathBox`] ready for measurement & painting.
pub fn layout_math(
    node: &MathNode,
    base_font_size: f32,
    style: MathStyle,
    theme: &MathTheme,
    window: &Window,
) -> MathBox {
    layout_math_with(node, base_font_size, style, theme, &GpuiTextShaper(window))
}

/// Backend-neutral TeX math layout shared between live GPUI preview and PDF export.
pub fn layout_math_with<S: TextShaper + ?Sized>(
    node: &MathNode,
    base_font_size: f32,
    style: MathStyle,
    theme: &MathTheme,
    shaper: &S,
) -> MathBox<S::Line> {
    let ctx = LayoutCtx {
        base_font_size,
        theme,
        shaper,
        variant: MathFontVariant::Normal,
    };
    ctx.layout_node(node, style)
}

struct LayoutCtx<'a, S: TextShaper + ?Sized> {
    base_font_size: f32,
    theme: &'a MathTheme,
    shaper: &'a S,
    variant: MathFontVariant,
}

impl<S: TextShaper + ?Sized> Clone for LayoutCtx<'_, S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S: TextShaper + ?Sized> Copy for LayoutCtx<'_, S> {}

impl<'a, S: TextShaper + ?Sized> LayoutCtx<'a, S> {
    fn font_size(self, style: MathStyle) -> f32 {
        (self.base_font_size * style.font_scale()).max(9.5)
    }

    fn axis_height(self, style: MathStyle) -> f32 {
        self.font_size(style) * 0.28
    }

    fn math_font(self, italic: bool, bold: bool) -> FontSpec {
        let (family, fallbacks, is_italic, weight) = match self.variant {
            MathFontVariant::Normal => (
                self.theme.math_font_family.clone(),
                vec![
                    "Cambria".to_string(),
                    "Times New Roman".to_string(),
                    self.theme.text_font_family.to_string(),
                ],
                italic,
                if bold {
                    FontWeight::BOLD
                } else {
                    FontWeight::NORMAL
                },
            ),
            MathFontVariant::Roman => (
                self.theme.math_font_family.clone(),
                vec![
                    "Cambria".to_string(),
                    "Times New Roman".to_string(),
                    self.theme.text_font_family.to_string(),
                ],
                false,
                FontWeight::NORMAL,
            ),
            MathFontVariant::Italic => (
                self.theme.math_font_family.clone(),
                vec!["Cambria".to_string(), "Times New Roman".to_string()],
                true,
                FontWeight::NORMAL,
            ),
            MathFontVariant::Bold => (
                self.theme.math_font_family.clone(),
                vec![
                    "Cambria".to_string(),
                    "Times New Roman".to_string(),
                    self.theme.text_font_family.to_string(),
                ],
                italic,
                FontWeight::BOLD,
            ),
            MathFontVariant::Blackboard | MathFontVariant::Calligraphic => (
                self.theme.math_font_family.clone(),
                vec!["Segoe UI Symbol".to_string(), "Cambria".to_string()],
                false,
                FontWeight::NORMAL,
            ),
            MathFontVariant::Sans => (
                self.theme.text_font_family.clone(),
                Vec::new(),
                false,
                FontWeight::NORMAL,
            ),
            MathFontVariant::Monospace => (
                self.theme.mono_font_family.clone(),
                Vec::new(),
                false,
                FontWeight::NORMAL,
            ),
        };

        FontSpec {
            family,
            fallbacks,
            weight,
            italic: is_italic,
        }
    }

    fn text_font(self, is_operator_name: bool) -> FontSpec {
        let (family, fallbacks) = if is_operator_name {
            (
                self.theme.math_font_family.clone(),
                vec![
                    "Cambria".to_string(),
                    "Times New Roman".to_string(),
                    self.theme.text_font_family.to_string(),
                ],
            )
        } else {
            (
                self.theme.text_font_family.clone(),
                vec![
                    "Segoe UI".to_string(),
                    self.theme.math_font_family.to_string(),
                ],
            )
        };
        FontSpec {
            family,
            fallbacks,
            weight: if self.variant == MathFontVariant::Bold {
                FontWeight::BOLD
            } else {
                FontWeight::NORMAL
            },
            italic: false,
        }
    }

    fn shape_glyph(
        self,
        text: &str,
        font: FontSpec,
        size_px: f32,
        color: Hsla,
        italic: bool,
    ) -> MathBox<S::Line> {
        if text.is_empty() {
            return MathBox::default();
        }
        let shaped = self.shaper.shape_single(text, font, size_px, color);
        let m = self.shaper.metrics(&shaped);
        // Tight visual italic overhang for serif math variables (improves `f^2`, `x_1`, `p(`).
        let italic_correction = if italic { size_px * 0.06 } else { 0.0 };
        MathBox {
            width: m.width,
            ascent: m.ascent,
            descent: m.descent,
            italic_correction,
            ops: vec![MathDrawOp::Glyph {
                x: 0.0,
                baseline_y: 0.0,
                shaped,
            }],
        }
    }

    fn layout_node(self, node: &MathNode, style: MathStyle) -> MathBox<S::Line> {
        match node {
            MathNode::Row(items) => self.layout_row(items, style),
            MathNode::Ident(ident) => {
                let rendered = match self.variant {
                    MathFontVariant::Blackboard => to_blackboard_bold(ident),
                    MathFontVariant::Calligraphic => to_calligraphic(ident),
                    _ => ident.clone(),
                };
                let italic = matches!(
                    self.variant,
                    MathFontVariant::Normal | MathFontVariant::Italic
                );
                let bold = self.variant == MathFontVariant::Bold;
                let fs = self.font_size(style);
                let mut mbox = self.shape_glyph(
                    &rendered,
                    self.math_font(italic, bold),
                    fs,
                    self.theme.color,
                    italic,
                );
                // Slight right breathing room after italic glyphs so `p(` or `q(` never clips.
                if italic {
                    mbox.width += fs * 0.055;
                }
                mbox
            }
            MathNode::Number(num) => {
                let rendered = if self.variant == MathFontVariant::Blackboard {
                    to_blackboard_bold(num)
                } else {
                    num.clone()
                };
                let fs = self.font_size(style);
                self.shape_glyph(
                    &rendered,
                    self.math_font(false, self.variant == MathFontVariant::Bold),
                    fs,
                    self.theme.color,
                    false,
                )
            }
            MathNode::Text {
                content,
                is_operator_name,
            } => {
                let fs = if *is_operator_name {
                    self.font_size(style)
                } else {
                    // CJK / prose text inside math looks optically balanced at ~0.88x math size.
                    self.font_size(style) * 0.88
                };
                self.shape_glyph(
                    content,
                    self.text_font(*is_operator_name),
                    fs,
                    self.theme.color,
                    false,
                )
            }
            MathNode::Symbol { text, italic, .. } => {
                let fs = self.font_size(style);
                let use_italic = *italic
                    && matches!(
                        self.variant,
                        MathFontVariant::Normal | MathFontVariant::Italic
                    );
                self.shape_glyph(
                    text,
                    self.math_font(use_italic, self.variant == MathFontVariant::Bold),
                    fs,
                    self.theme.color,
                    use_italic,
                )
            }
            MathNode::BigOp {
                symbol, is_word, ..
            } => self.layout_big_op(symbol, *is_word, style),
            MathNode::Script { base, sub, sup } => {
                self.layout_script(base, sub.as_deref(), sup.as_deref(), style)
            }
            MathNode::Frac {
                num,
                den,
                style: frac_style,
            } => self.layout_frac(num, den, *frac_style, style),
            MathNode::Sqrt { index, body } => self.layout_sqrt(index.as_deref(), body, style),
            MathNode::Delimited { left, right, body } => {
                self.layout_delimited(*left, *right, body, style)
            }
            MathNode::Boxed(inner) => self.layout_boxed(inner, style),
            MathNode::OverUnder { base, over, under } => {
                self.layout_over_under(base, over.as_deref(), under.as_deref(), style)
            }
            MathNode::Accent { kind, body } => self.layout_accent(*kind, body, style),
            MathNode::Space(em) => MathBox {
                width: self.font_size(style) * *em,
                ascent: 0.0,
                descent: 0.0,
                italic_correction: 0.0,
                ops: Vec::new(),
            },
            MathNode::Matrix { kind, rows } => self.layout_matrix(*kind, rows, style),
            MathNode::Styled { variant, body } => {
                let nested = LayoutCtx {
                    variant: *variant,
                    ..self
                };
                nested.layout_node(body, style)
            }
            MathNode::StyleSwitch(_) => MathBox::default(),
            MathNode::UnknownCommand(cmd) => {
                let fs = self.font_size(style) * 0.85;
                self.shape_glyph(
                    cmd,
                    self.text_font(false),
                    fs,
                    self.theme.error_color,
                    false,
                )
            }
        }
    }

    fn layout_row(self, items: &[MathNode], initial_style: MathStyle) -> MathBox<S::Line> {
        let mut style = initial_style;
        let mut x = 0.0f32;
        let mut ascent = 0.0f32;
        let mut descent = 0.0f32;
        let mut ops = Vec::new();
        let mut prev_class: Option<AtomClass> = None;

        for node in items {
            if let MathNode::StyleSwitch(ov) = node {
                style = match ov {
                    StyleOverride::Display => MathStyle::Display,
                    StyleOverride::Text => MathStyle::Text,
                    StyleOverride::Script => MathStyle::Script,
                    StyleOverride::ScriptScript => MathStyle::ScriptScript,
                };
                continue;
            }

            let raw_class = classify_node(node);
            // Convert binary `+`/`-` into unary prefix when preceded by start/open/bin/rel/punct.
            let class = if raw_class == AtomClass::Bin
                && matches!(
                    prev_class,
                    None | Some(
                        AtomClass::Open
                            | AtomClass::Bin
                            | AtomClass::Rel
                            | AtomClass::Punct
                            | AtomClass::Prefix
                            | AtomClass::BigOp
                    )
                ) {
                AtomClass::Prefix
            } else {
                raw_class
            };

            if let Some(prev) = prev_class {
                let gap = spacing_between(prev, class, style) * self.font_size(style);
                x += gap;
            }

            let child = self.layout_node(node, style);
            ascent = ascent.max(child.ascent);
            descent = descent.max(child.descent);
            let w = child.width;
            child.append_translated(x, 0.0, &mut ops);
            x += w;

            if !matches!(node, MathNode::Space(_)) {
                prev_class = Some(class);
            }
        }

        MathBox {
            width: x.max(0.0),
            ascent,
            descent,
            italic_correction: 0.0,
            ops,
        }
    }

    fn layout_big_op(self, symbol: &str, is_word: bool, style: MathStyle) -> MathBox<S::Line> {
        if is_word {
            let fs = self.font_size(style);
            return self.shape_glyph(symbol, self.text_font(true), fs, self.theme.color, false);
        }

        let scale = match style {
            MathStyle::Display => 1.52,
            MathStyle::Text => 1.15,
            MathStyle::Script => 1.0,
            MathStyle::ScriptScript => 0.9,
        };
        let fs = self.font_size(style) * scale;
        let raw = self.shape_glyph(
            symbol,
            self.math_font(false, false),
            fs,
            self.theme.color,
            false,
        );

        // Vertically center the big operator around the math axis.
        let axis = self.axis_height(style);
        let raw_mid = (raw.ascent - raw.descent) * 0.5;
        let shift_y = raw_mid - axis; // positive pushes downward
        let mut ops = Vec::with_capacity(raw.ops.len());
        let width = raw.width;
        let new_ascent = (raw.ascent - shift_y).max(0.0);
        let new_descent = (raw.descent + shift_y).max(0.0);
        raw.append_translated(0.0, shift_y, &mut ops);

        MathBox {
            width,
            ascent: new_ascent,
            descent: new_descent,
            italic_correction: 0.0,
            ops,
        }
    }

    fn layout_script(
        self,
        base: &MathNode,
        sub: Option<&MathNode>,
        sup: Option<&MathNode>,
        style: MathStyle,
    ) -> MathBox<S::Line> {
        let base_box = self.layout_node(base, style);
        let script_style = style.script_style();
        let sub_box = sub.map(|n| self.layout_node(n, script_style));
        let sup_box = sup.map(|n| self.layout_node(n, script_style));

        // Decide whether limits go above/below (TeX `\sum_{k=1}^n` in display mode) vs side.
        let use_above_below = match base {
            MathNode::BigOp {
                limits_default,
                limits_override,
                ..
            } => match limits_override {
                LimitsMode::AboveBelow => true,
                LimitsMode::Side => false,
                LimitsMode::Auto => *limits_default && style == MathStyle::Display,
            },
            _ => false,
        };

        if use_above_below {
            return self.stack_limits_above_below(base_box, sup_box, sub_box, style);
        }

        let em = self.font_size(style);
        let mut ops = Vec::new();
        let base_w = base_box.width;
        let base_ascent = base_box.ascent;
        let base_descent = base_box.descent;
        let base_italic = base_box.italic_correction;
        base_box.append_translated(0.0, 0.0, &mut ops);

        let mut total_w = base_w;
        let mut total_ascent = base_ascent;
        let mut total_descent = base_descent;

        // Compute side-script vertical offsets cleanly with anti-collision guard.
        let mut sup_y = -(base_ascent * 0.56).max(em * 0.38);
        let mut sub_y = (base_descent + em * 0.14).max(em * 0.24);

        if let (Some(sb), Some(pb)) = (&sub_box, &sup_box) {
            // Ensure minimum vertical clearance between bottom of sup and top of sub.
            let sup_bottom = sup_y + pb.descent;
            let sub_top = sub_y - sb.ascent;
            let min_gap = em * 0.10;
            if sub_top - sup_bottom < min_gap {
                let delta = (min_gap - (sub_top - sup_bottom)) * 0.5;
                sup_y -= delta;
                sub_y += delta;
            }
        }

        if let Some(pb) = sup_box {
            let sx = base_w + base_italic * 0.35;
            total_w = total_w.max(sx + pb.width + em * 0.04);
            total_ascent = total_ascent.max((-sup_y) + pb.ascent);
            total_descent = total_descent.max(sup_y + pb.descent);
            pb.append_translated(sx, sup_y, &mut ops);
        }

        if let Some(sb) = sub_box {
            let sx = (base_w - base_italic * 0.25).max(base_w * 0.92);
            total_w = total_w.max(sx + sb.width + em * 0.04);
            total_ascent = total_ascent.max((-sub_y) + sb.ascent);
            total_descent = total_descent.max(sub_y + sb.descent);
            sb.append_translated(sx, sub_y, &mut ops);
        }

        MathBox {
            width: total_w,
            ascent: total_ascent,
            descent: total_descent,
            italic_correction: 0.0,
            ops,
        }
    }

    fn stack_limits_above_below(
        self,
        base: MathBox<S::Line>,
        over: Option<MathBox<S::Line>>,
        under: Option<MathBox<S::Line>>,
        style: MathStyle,
    ) -> MathBox<S::Line> {
        let em = self.font_size(style);
        let gap_over = em * 0.02;
        let gap_under = em * 0.05;
        let width = base
            .width
            .max(over.as_ref().map_or(0.0, |b| b.width))
            .max(under.as_ref().map_or(0.0, |b| b.width));

        let mut ops = Vec::new();
        let base_x = (width - base.width) * 0.5;
        let mut ascent = base.ascent;
        let mut descent = base.descent;
        base.append_translated(base_x, 0.0, &mut ops);

        if let Some(ov) = over {
            let ox = (width - ov.width) * 0.5;
            let oy = -(ascent + gap_over + ov.descent * 0.35);
            ascent = (-oy) + ov.ascent;
            ov.append_translated(ox, oy, &mut ops);
        }

        if let Some(un) = under {
            let ux = (width - un.width) * 0.5;
            let uy = descent + gap_under + un.ascent * 0.78;
            descent = uy + un.descent;
            un.append_translated(ux, uy, &mut ops);
        }

        MathBox {
            width,
            ascent,
            descent,
            italic_correction: 0.0,
            ops,
        }
    }

    fn layout_frac(
        self,
        num: &MathNode,
        den: &MathNode,
        frac_style: FracStyle,
        style: MathStyle,
    ) -> MathBox<S::Line> {
        let child_style = match frac_style {
            FracStyle::Display => MathStyle::Display,
            FracStyle::Text => MathStyle::Script,
            FracStyle::Auto | FracStyle::Binom => style.frac_child_style(),
        };

        // Slightly refine display-fraction child scale (~0.92x) to match classic TeX/KaTeX density.
        let child_ctx = if style == MathStyle::Display && frac_style == FracStyle::Auto {
            LayoutCtx {
                base_font_size: self.base_font_size * 0.92,
                ..self
            }
        } else {
            self
        };

        let num_box = child_ctx.layout_node(num, child_style);
        let den_box = child_ctx.layout_node(den, child_style);

        let em = self.font_size(style);
        let axis = self.axis_height(style);
        let rule_h = (em * 0.052).clamp(0.9, 1.35);
        let pad_x = em * 0.13;
        let gap_num = em * 0.12;
        let gap_den = em * 0.07;

        let inner_w = num_box.width.max(den_box.width);
        let bar_w = inner_w + pad_x * 2.0;

        // Position numerator above the rule and denominator below with optical leading trim
        // so digits/variables look symmetrically spaced around the horizontal vinculum bar.
        let rule_top = -axis - rule_h * 0.5;
        let rule_bot = -axis + rule_h * 0.5;
        let num_eff_descent = if num_box.descent <= em * 0.34 {
            num_box.descent * 0.55
        } else {
            num_box.descent
        };
        let den_eff_ascent = if den_box.ascent <= em * 1.15 {
            (den_box.ascent - em * 0.14).max(em * 0.62)
        } else {
            den_box.ascent
        };
        let num_baseline_y = rule_top - gap_num - num_eff_descent;
        let den_baseline_y = rule_bot + gap_den + den_eff_ascent;

        let num_x = (bar_w - num_box.width) * 0.5;
        let den_x = (bar_w - den_box.width) * 0.5;

        let ascent = (-num_baseline_y) + num_box.ascent;
        let descent = den_baseline_y + den_box.descent;

        let mut ops = Vec::new();
        num_box.append_translated(num_x, num_baseline_y, &mut ops);
        den_box.append_translated(den_x, den_baseline_y, &mut ops);

        if frac_style != FracStyle::Binom {
            ops.push(MathDrawOp::Rect {
                x: 0.0,
                y: rule_top,
                width: bar_w,
                height: rule_h,
                fill: Some(self.theme.color),
                border_color: None,
                border_width: 0.0,
                corner_radius: 0.0,
            });
        }

        // Small side margins around fractions so adjacent symbols never collide with the bar.
        let side_margin = em * 0.08;
        let mut core = MathBox {
            width: bar_w,
            ascent,
            descent,
            italic_correction: 0.0,
            ops,
        };

        if frac_style == FracStyle::Binom {
            return self.wrap_box_with_delimiters(
                Delimiter::ParenLeft,
                Delimiter::ParenRight,
                core,
                style,
            );
        }

        let mut final_ops = Vec::with_capacity(core.ops.len());
        let w = core.width + side_margin * 2.0;
        let a = core.ascent;
        let d = core.descent;
        core.append_translated(side_margin, 0.0, &mut final_ops);
        core = MathBox {
            width: w,
            ascent: a,
            descent: d,
            italic_correction: 0.0,
            ops: final_ops,
        };
        core
    }

    fn layout_sqrt(
        self,
        index: Option<&MathNode>,
        body: &MathNode,
        style: MathStyle,
    ) -> MathBox<S::Line> {
        let em = self.font_size(style);
        let body_box = self.layout_node(body, style);
        let stroke_w = (em * 0.06).clamp(1.0, 1.5);
        let top_gap = em * 0.16;
        let right_pad = em * 0.10;

        let body_ascent = body_box.ascent.max(em * 0.65);
        let body_descent = body_box.descent;
        let overbar_y = -(body_ascent + top_gap);
        let total_h = (body_ascent + top_gap) + body_descent;

        let radical_w = (em * 0.56).max(total_h * 0.24).min(em * 0.95);
        let bottom_y = body_descent * 0.85 + em * 0.04;
        let hook_y = overbar_y + total_h * 0.58;
        let mut prefix_w = 0.0f32;
        let mut ops = Vec::new();
        let mut extra_ascent = 0.0f32;

        if let Some(idx_node) = index {
            let idx_box = self.layout_node(idx_node, MathStyle::ScriptScript);
            let idx_x = 0.0f32;
            let idx_baseline_y = hook_y - em * 0.14;
            extra_ascent = ((-idx_baseline_y) + idx_box.ascent).max(0.0);
            prefix_w = (idx_box.width - radical_w * 0.12).max(em * 0.10);
            idx_box.append_translated(idx_x, idx_baseline_y, &mut ops);
        }

        let rx = prefix_w;
        let body_x = rx + radical_w + em * 0.06;
        let body_w = body_box.width;
        let bar_start_x = rx + radical_w * 0.90;
        let bar_end_x = body_x + body_w + right_pad;

        // Crisp vector radical hook + upstroke, paired with a pixel-sharp horizontal vinculum quad.
        ops.push(MathDrawOp::Stroke {
            cmds: vec![
                PathCmd::MoveTo(rx + radical_w * 0.06, hook_y + em * 0.06),
                PathCmd::LineTo(rx + radical_w * 0.28, hook_y),
                PathCmd::LineTo(rx + radical_w * 0.54, bottom_y),
                PathCmd::LineTo(rx + radical_w * 0.94, overbar_y),
            ],
            width: stroke_w,
            color: self.theme.color,
        });
        ops.push(MathDrawOp::Rect {
            x: bar_start_x,
            y: overbar_y - stroke_w * 0.5,
            width: (bar_end_x - bar_start_x).max(0.0),
            height: stroke_w,
            fill: Some(self.theme.color),
            border_color: None,
            border_width: 0.0,
            corner_radius: 0.0,
        });

        body_box.append_translated(body_x, 0.0, &mut ops);

        MathBox {
            width: bar_end_x + em * 0.08,
            ascent: (body_ascent + top_gap + stroke_w).max(extra_ascent),
            descent: body_descent.max(bottom_y + stroke_w * 0.5),
            italic_correction: 0.0,
            ops,
        }
    }

    fn layout_delimited(
        self,
        left: Delimiter,
        right: Delimiter,
        body: &MathNode,
        style: MathStyle,
    ) -> MathBox<S::Line> {
        let body_box = self.layout_node(body, style);
        self.wrap_box_with_delimiters(left, right, body_box, style)
    }

    fn wrap_box_with_delimiters(
        self,
        left: Delimiter,
        right: Delimiter,
        body: MathBox<S::Line>,
        style: MathStyle,
    ) -> MathBox<S::Line> {
        let em = self.font_size(style);
        let axis = self.axis_height(style);
        // Symmetric vertical span around the math axis (TeX delimiter sizing rule).
        let half_h = (body.ascent - axis).max(body.descent + axis).max(em * 0.55) + em * 0.08;
        let top_y = -axis - half_h;
        let bot_y = -axis + half_h;
        let stroke_w = (em * 0.065).clamp(1.0, 1.5);

        let mut x = 0.0f32;
        let mut ops = Vec::new();
        let mut ascent = body.ascent.max(-top_y);
        let mut descent = body.descent.max(bot_y);

        if left != Delimiter::None {
            let d = self.layout_stretchy_delimiter(left, top_y, bot_y, stroke_w, style);
            ascent = ascent.max(d.ascent);
            descent = descent.max(d.descent);
            let w = d.width;
            d.append_translated(x, 0.0, &mut ops);
            x += w + em * 0.12;
        }

        let bw = body.width;
        body.append_translated(x, 0.0, &mut ops);
        x += bw;

        if right != Delimiter::None {
            x += em * 0.14;
            let d = self.layout_stretchy_delimiter(right, top_y, bot_y, stroke_w, style);
            ascent = ascent.max(d.ascent);
            descent = descent.max(d.descent);
            let w = d.width;
            d.append_translated(x, 0.0, &mut ops);
            x += w;
        }

        MathBox {
            width: x,
            ascent,
            descent,
            italic_correction: 0.0,
            ops,
        }
    }

    fn layout_stretchy_delimiter(
        self,
        delim: Delimiter,
        top_y: f32,
        bot_y: f32,
        stroke_w: f32,
        style: MathStyle,
    ) -> MathBox<S::Line> {
        let em = self.font_size(style);
        let height = bot_y - top_y;
        let mid_y = (top_y + bot_y) * 0.5;

        // If normal height, use native Cambria Math glyph for unmatched optical beauty.
        if height <= em * 1.45 {
            let glyph = match delim {
                Delimiter::None => "",
                Delimiter::ParenLeft => "(",
                Delimiter::ParenRight => ")",
                Delimiter::BracketLeft => "[",
                Delimiter::BracketRight => "]",
                Delimiter::BraceLeft => "{",
                Delimiter::BraceRight => "}",
                Delimiter::Pipe => "|",
                Delimiter::DoublePipe => "‖",
                Delimiter::AngleLeft => "⟨",
                Delimiter::AngleRight => "⟩",
                Delimiter::FloorLeft => "⌊",
                Delimiter::FloorRight => "⌋",
                Delimiter::CeilLeft => "⌈",
                Delimiter::CeilRight => "⌉",
                Delimiter::Slash => "/",
                Delimiter::Backslash => "\\",
            };
            return self.shape_glyph(
                glyph,
                self.math_font(false, false),
                em,
                self.theme.color,
                false,
            );
        }

        // Stretchy crisp vector delimiters for tall fractions, matrices, and cases.
        let mut ops = Vec::new();
        let w = match delim {
            Delimiter::None => 0.0,
            Delimiter::Pipe => {
                let cx = em * 0.16;
                ops.push(MathDrawOp::Stroke {
                    cmds: vec![PathCmd::MoveTo(cx, top_y), PathCmd::LineTo(cx, bot_y)],
                    width: stroke_w,
                    color: self.theme.color,
                });
                em * 0.32
            }
            Delimiter::DoublePipe => {
                let x1 = em * 0.14;
                let x2 = em * 0.32;
                ops.push(MathDrawOp::Stroke {
                    cmds: vec![
                        PathCmd::MoveTo(x1, top_y),
                        PathCmd::LineTo(x1, bot_y),
                        PathCmd::MoveTo(x2, top_y),
                        PathCmd::LineTo(x2, bot_y),
                    ],
                    width: stroke_w,
                    color: self.theme.color,
                });
                em * 0.46
            }
            Delimiter::ParenLeft => {
                let width = (em * 0.36).max(height * 0.09).min(em * 0.56);
                ops.push(MathDrawOp::Stroke {
                    cmds: vec![
                        PathCmd::MoveTo(width * 0.88, top_y),
                        PathCmd::QuadTo {
                            ctrl_x: width * 0.02,
                            ctrl_y: mid_y,
                            to_x: width * 0.88,
                            to_y: bot_y,
                        },
                    ],
                    width: stroke_w * 1.05,
                    color: self.theme.color,
                });
                width
            }
            Delimiter::ParenRight => {
                let width = (em * 0.36).max(height * 0.09).min(em * 0.56);
                ops.push(MathDrawOp::Stroke {
                    cmds: vec![
                        PathCmd::MoveTo(width * 0.12, top_y),
                        PathCmd::QuadTo {
                            ctrl_x: width * 0.98,
                            ctrl_y: mid_y,
                            to_x: width * 0.12,
                            to_y: bot_y,
                        },
                    ],
                    width: stroke_w * 1.05,
                    color: self.theme.color,
                });
                width
            }
            Delimiter::BracketLeft => {
                let width = em * 0.34;
                let x_bar = width * 0.25;
                ops.push(MathDrawOp::Stroke {
                    cmds: vec![
                        PathCmd::MoveTo(width * 0.92, top_y),
                        PathCmd::LineTo(x_bar, top_y),
                        PathCmd::LineTo(x_bar, bot_y),
                        PathCmd::LineTo(width * 0.92, bot_y),
                    ],
                    width: stroke_w,
                    color: self.theme.color,
                });
                width
            }
            Delimiter::BracketRight => {
                let width = em * 0.34;
                let x_bar = width * 0.75;
                ops.push(MathDrawOp::Stroke {
                    cmds: vec![
                        PathCmd::MoveTo(width * 0.08, top_y),
                        PathCmd::LineTo(x_bar, top_y),
                        PathCmd::LineTo(x_bar, bot_y),
                        PathCmd::LineTo(width * 0.08, bot_y),
                    ],
                    width: stroke_w,
                    color: self.theme.color,
                });
                width
            }
            Delimiter::BraceLeft => {
                let width = em * 0.48;
                let x_tip = width * 0.12;
                let x_mid = width * 0.52;
                let x_end = width * 0.90;
                let r = (em * 0.22).min(height * 0.18);
                ops.push(MathDrawOp::Stroke {
                    cmds: vec![
                        PathCmd::MoveTo(x_end, top_y),
                        PathCmd::QuadTo {
                            ctrl_x: x_mid,
                            ctrl_y: top_y,
                            to_x: x_mid,
                            to_y: top_y + r,
                        },
                        PathCmd::LineTo(x_mid, mid_y - r),
                        PathCmd::QuadTo {
                            ctrl_x: x_mid,
                            ctrl_y: mid_y,
                            to_x: x_tip,
                            to_y: mid_y,
                        },
                        PathCmd::QuadTo {
                            ctrl_x: x_mid,
                            ctrl_y: mid_y,
                            to_x: x_mid,
                            to_y: mid_y + r,
                        },
                        PathCmd::LineTo(x_mid, bot_y - r),
                        PathCmd::QuadTo {
                            ctrl_x: x_mid,
                            ctrl_y: bot_y,
                            to_x: x_end,
                            to_y: bot_y,
                        },
                    ],
                    width: stroke_w,
                    color: self.theme.color,
                });
                width
            }
            Delimiter::BraceRight => {
                let width = em * 0.48;
                let x_tip = width * 0.88;
                let x_mid = width * 0.48;
                let x_end = width * 0.10;
                let r = (em * 0.22).min(height * 0.18);
                ops.push(MathDrawOp::Stroke {
                    cmds: vec![
                        PathCmd::MoveTo(x_end, top_y),
                        PathCmd::QuadTo {
                            ctrl_x: x_mid,
                            ctrl_y: top_y,
                            to_x: x_mid,
                            to_y: top_y + r,
                        },
                        PathCmd::LineTo(x_mid, mid_y - r),
                        PathCmd::QuadTo {
                            ctrl_x: x_mid,
                            ctrl_y: mid_y,
                            to_x: x_tip,
                            to_y: mid_y,
                        },
                        PathCmd::QuadTo {
                            ctrl_x: x_mid,
                            ctrl_y: mid_y,
                            to_x: x_mid,
                            to_y: mid_y + r,
                        },
                        PathCmd::LineTo(x_mid, bot_y - r),
                        PathCmd::QuadTo {
                            ctrl_x: x_mid,
                            ctrl_y: bot_y,
                            to_x: x_end,
                            to_y: bot_y,
                        },
                    ],
                    width: stroke_w,
                    color: self.theme.color,
                });
                width
            }
            Delimiter::AngleLeft => {
                let width = em * 0.42;
                ops.push(MathDrawOp::Stroke {
                    cmds: vec![
                        PathCmd::MoveTo(width * 0.88, top_y),
                        PathCmd::LineTo(width * 0.12, mid_y),
                        PathCmd::LineTo(width * 0.88, bot_y),
                    ],
                    width: stroke_w,
                    color: self.theme.color,
                });
                width
            }
            Delimiter::AngleRight => {
                let width = em * 0.42;
                ops.push(MathDrawOp::Stroke {
                    cmds: vec![
                        PathCmd::MoveTo(width * 0.12, top_y),
                        PathCmd::LineTo(width * 0.88, mid_y),
                        PathCmd::LineTo(width * 0.12, bot_y),
                    ],
                    width: stroke_w,
                    color: self.theme.color,
                });
                width
            }
            Delimiter::FloorLeft => {
                let width = em * 0.34;
                let x_bar = width * 0.25;
                ops.push(MathDrawOp::Stroke {
                    cmds: vec![
                        PathCmd::MoveTo(x_bar, top_y),
                        PathCmd::LineTo(x_bar, bot_y),
                        PathCmd::LineTo(width * 0.92, bot_y),
                    ],
                    width: stroke_w,
                    color: self.theme.color,
                });
                width
            }
            Delimiter::FloorRight => {
                let width = em * 0.34;
                let x_bar = width * 0.75;
                ops.push(MathDrawOp::Stroke {
                    cmds: vec![
                        PathCmd::MoveTo(x_bar, top_y),
                        PathCmd::LineTo(x_bar, bot_y),
                        PathCmd::LineTo(width * 0.08, bot_y),
                    ],
                    width: stroke_w,
                    color: self.theme.color,
                });
                width
            }
            Delimiter::CeilLeft => {
                let width = em * 0.34;
                let x_bar = width * 0.25;
                ops.push(MathDrawOp::Stroke {
                    cmds: vec![
                        PathCmd::MoveTo(width * 0.92, top_y),
                        PathCmd::LineTo(x_bar, top_y),
                        PathCmd::LineTo(x_bar, bot_y),
                    ],
                    width: stroke_w,
                    color: self.theme.color,
                });
                width
            }
            Delimiter::CeilRight => {
                let width = em * 0.34;
                let x_bar = width * 0.75;
                ops.push(MathDrawOp::Stroke {
                    cmds: vec![
                        PathCmd::MoveTo(width * 0.08, top_y),
                        PathCmd::LineTo(x_bar, top_y),
                        PathCmd::LineTo(x_bar, bot_y),
                    ],
                    width: stroke_w,
                    color: self.theme.color,
                });
                width
            }
            Delimiter::Slash => {
                let width = em * 0.44;
                ops.push(MathDrawOp::Stroke {
                    cmds: vec![
                        PathCmd::MoveTo(width * 0.85, top_y),
                        PathCmd::LineTo(width * 0.15, bot_y),
                    ],
                    width: stroke_w,
                    color: self.theme.color,
                });
                width
            }
            Delimiter::Backslash => {
                let width = em * 0.44;
                ops.push(MathDrawOp::Stroke {
                    cmds: vec![
                        PathCmd::MoveTo(width * 0.15, top_y),
                        PathCmd::LineTo(width * 0.85, bot_y),
                    ],
                    width: stroke_w,
                    color: self.theme.color,
                });
                width
            }
        };

        MathBox {
            width: w,
            ascent: (-top_y).max(0.0),
            descent: bot_y.max(0.0),
            italic_correction: 0.0,
            ops,
        }
    }

    fn layout_boxed(self, inner: &MathNode, style: MathStyle) -> MathBox<S::Line> {
        let em = self.font_size(style);
        let child = self.layout_node(inner, style);
        let pad_x = em * 0.42;
        let pad_y = em * 0.34;
        let border_w = 1.0f32;

        let total_w = child.width + pad_x * 2.0 + border_w * 2.0;
        let ascent = child.ascent + pad_y + border_w;
        let descent = child.descent + pad_y + border_w;

        let mut ops = Vec::with_capacity(child.ops.len() + 1);
        ops.push(MathDrawOp::Rect {
            x: 0.0,
            y: -ascent,
            width: total_w,
            height: ascent + descent,
            fill: None,
            border_color: Some(self.theme.box_border),
            border_width: border_w,
            corner_radius: 0.0,
        });
        child.append_translated(pad_x + border_w, 0.0, &mut ops);

        MathBox {
            width: total_w,
            ascent,
            descent,
            italic_correction: 0.0,
            ops,
        }
    }

    fn layout_over_under(
        self,
        base: &MathNode,
        over: Option<&MathNode>,
        under: Option<&MathNode>,
        style: MathStyle,
    ) -> MathBox<S::Line> {
        let base_box = self.layout_node(base, style);
        let script_style = style.script_style();
        let over_box = over.map(|n| self.layout_node(n, script_style));
        let under_box = under.map(|n| self.layout_node(n, script_style));
        self.stack_limits_above_below(base_box, over_box, under_box, style)
    }

    fn layout_accent(
        self,
        kind: AccentKind,
        body: &MathNode,
        style: MathStyle,
    ) -> MathBox<S::Line> {
        let em = self.font_size(style);
        let child = self.layout_node(body, style);
        let w = child.width.max(em * 0.45);
        let stroke_w = (em * 0.055).clamp(0.9, 1.35);
        let mut ascent = child.ascent;
        let mut descent = child.descent;
        let mut ops = Vec::new();
        child.append_translated(0.0, 0.0, &mut ops);

        // Optical top of glyph (avoid floating accents high above x-height letters like `x`, `v`).
        let visual_top = if is_x_height_node(body) {
            em * 0.56
        } else {
            (ascent * 0.84).max(em * 0.72)
        };
        let top_gap = em * 0.10;
        match kind {
            AccentKind::Bar | AccentKind::Overline => {
                let y = -(visual_top + top_gap);
                ops.push(MathDrawOp::Rect {
                    x: 0.0,
                    y,
                    width: w,
                    height: stroke_w,
                    fill: Some(self.theme.color),
                    border_color: None,
                    border_width: 0.0,
                    corner_radius: 0.0,
                });
                ascent = ascent.max(visual_top + top_gap + stroke_w + em * 0.06);
            }
            AccentKind::Underline => {
                let y = descent + top_gap;
                ops.push(MathDrawOp::Rect {
                    x: 0.0,
                    y,
                    width: w,
                    height: stroke_w,
                    fill: Some(self.theme.color),
                    border_color: None,
                    border_width: 0.0,
                    corner_radius: 0.0,
                });
                descent += top_gap + stroke_w + em * 0.05;
            }
            AccentKind::Hat | AccentKind::WideHat => {
                let y_base = -(visual_top + em * 0.08);
                let peak_h = em * 0.16;
                let inset = if kind == AccentKind::WideHat {
                    0.0
                } else {
                    (w - em * 0.42).max(0.0) * 0.5
                };
                ops.push(MathDrawOp::Stroke {
                    cmds: vec![
                        PathCmd::MoveTo(inset, y_base),
                        PathCmd::LineTo(w * 0.5, y_base - peak_h),
                        PathCmd::LineTo(w - inset, y_base),
                    ],
                    width: stroke_w,
                    color: self.theme.color,
                });
                ascent = ascent.max(visual_top + peak_h + em * 0.14);
            }
            AccentKind::Tilde | AccentKind::WideTilde => {
                let y = -(visual_top + em * 0.12);
                let amp = em * 0.09;
                ops.push(MathDrawOp::Stroke {
                    cmds: vec![
                        PathCmd::MoveTo(0.0, y),
                        PathCmd::QuadTo {
                            ctrl_x: w * 0.25,
                            ctrl_y: y - amp * 1.6,
                            to_x: w * 0.5,
                            to_y: y,
                        },
                        PathCmd::QuadTo {
                            ctrl_x: w * 0.75,
                            ctrl_y: y + amp * 1.6,
                            to_x: w,
                            to_y: y,
                        },
                    ],
                    width: stroke_w,
                    color: self.theme.color,
                });
                ascent = ascent.max(visual_top + em * 0.24);
            }
            AccentKind::Vec => {
                let y = -(visual_top + em * 0.13);
                let head = em * 0.13;
                ops.push(MathDrawOp::Stroke {
                    cmds: vec![
                        PathCmd::MoveTo(0.0, y),
                        PathCmd::LineTo(w, y),
                        PathCmd::MoveTo(w - head, y - head * 0.65),
                        PathCmd::LineTo(w, y),
                        PathCmd::LineTo(w - head, y + head * 0.65),
                    ],
                    width: stroke_w,
                    color: self.theme.color,
                });
                ascent = ascent.max(visual_top + em * 0.26);
            }
            AccentKind::Dot | AccentKind::DDot => {
                let y = -(visual_top + em * 0.16);
                let r = (em * 0.065).clamp(1.0, 1.8);
                if kind == AccentKind::Dot {
                    ops.push(MathDrawOp::Rect {
                        x: w * 0.5 - r,
                        y: y - r,
                        width: r * 2.0,
                        height: r * 2.0,
                        fill: Some(self.theme.color),
                        border_color: None,
                        border_width: 0.0,
                        corner_radius: r,
                    });
                } else {
                    let sep = em * 0.12;
                    for cx in [w * 0.5 - sep, w * 0.5 + sep] {
                        ops.push(MathDrawOp::Rect {
                            x: cx - r,
                            y: y - r,
                            width: r * 2.0,
                            height: r * 2.0,
                            fill: Some(self.theme.color),
                            border_color: None,
                            border_width: 0.0,
                            corner_radius: r,
                        });
                    }
                }
                ascent = ascent.max(visual_top + em * 0.26);
            }
        }

        MathBox {
            width: w,
            ascent,
            descent,
            italic_correction: 0.0,
            ops,
        }
    }

    fn layout_matrix(
        self,
        kind: MatrixKind,
        rows: &[Vec<MathNode>],
        style: MathStyle,
    ) -> MathBox<S::Line> {
        if rows.is_empty() {
            return MathBox::default();
        }
        let em = self.font_size(style);
        let cell_style = match kind {
            MatrixKind::Aligned | MatrixKind::Gathered => style,
            _ => MathStyle::Text,
        };

        let max_cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        let mut measured_rows: Vec<Vec<MathBox<S::Line>>> = Vec::with_capacity(rows.len());
        let mut col_widths = vec![0.0f32; max_cols];
        let mut row_ascents = Vec::with_capacity(rows.len());
        let mut row_descents = Vec::with_capacity(rows.len());

        for row in rows {
            let mut mrow = Vec::with_capacity(row.len());
            let mut ra = em * 0.68;
            let mut rd = em * 0.24;
            for (c_idx, cell) in row.iter().enumerate() {
                let m = self.layout_node(cell, cell_style);
                col_widths[c_idx] = col_widths[c_idx].max(m.width);
                ra = ra.max(m.ascent);
                rd = rd.max(m.descent);
                mrow.push(m);
            }
            row_ascents.push(ra);
            row_descents.push(rd);
            measured_rows.push(mrow);
        }

        let col_gap = match kind {
            MatrixKind::Aligned => em * 0.30,
            MatrixKind::Cases => em * 0.90,
            _ => em * 0.85,
        };
        let row_gap = em * 0.42;

        let total_w: f32 =
            col_widths.iter().sum::<f32>() + col_gap * max_cols.saturating_sub(1) as f32;
        let total_h: f32 = row_ascents
            .iter()
            .zip(&row_descents)
            .map(|(a, d)| a + d)
            .sum::<f32>()
            + row_gap * rows.len().saturating_sub(1) as f32;

        // Center the entire matrix vertically around the math axis!
        let axis = self.axis_height(style);
        let top_y = -axis - total_h * 0.5;
        let mut ops = Vec::new();
        let mut cur_y = top_y;

        for (r_idx, mrow) in measured_rows.into_iter().enumerate() {
            let baseline_y = cur_y + row_ascents[r_idx];
            let mut cur_x = 0.0f32;
            for (c_idx, cell) in mrow.into_iter().enumerate() {
                let cw = col_widths[c_idx];
                let cell_x = match kind {
                    // `aligned`: right-align even columns (LHS), left-align odd columns (RHS)
                    MatrixKind::Aligned => {
                        if c_idx % 2 == 0 {
                            cur_x + (cw - cell.width)
                        } else {
                            cur_x
                        }
                    }
                    MatrixKind::Cases => cur_x,
                    _ => cur_x + (cw - cell.width) * 0.5,
                };
                cell.append_translated(cell_x, baseline_y, &mut ops);
                cur_x += cw + col_gap;
            }
            cur_y += row_ascents[r_idx] + row_descents[r_idx] + row_gap;
        }

        let core = MathBox {
            width: total_w,
            ascent: (-top_y).max(0.0),
            descent: (top_y + total_h).max(0.0),
            italic_correction: 0.0,
            ops,
        };

        let (left, right) = match kind {
            MatrixKind::Plain | MatrixKind::Aligned | MatrixKind::Gathered => {
                return core;
            }
            MatrixKind::Paren => (Delimiter::ParenLeft, Delimiter::ParenRight),
            MatrixKind::Bracket => (Delimiter::BracketLeft, Delimiter::BracketRight),
            MatrixKind::Brace => (Delimiter::BraceLeft, Delimiter::BraceRight),
            MatrixKind::Pipe => (Delimiter::Pipe, Delimiter::Pipe),
            MatrixKind::DoublePipe => (Delimiter::DoublePipe, Delimiter::DoublePipe),
            MatrixKind::Cases => (Delimiter::BraceLeft, Delimiter::None),
        };

        self.wrap_box_with_delimiters(left, right, core, style)
    }
}

fn is_x_height_node(node: &MathNode) -> bool {
    match node {
        MathNode::Ident(s) => {
            s.len() == 1
                && matches!(
                    s.as_bytes()[0],
                    b'a' | b'c'
                        | b'e'
                        | b'g'
                        | b'm'
                        | b'n'
                        | b'o'
                        | b'p'
                        | b'q'
                        | b'r'
                        | b's'
                        | b'u'
                        | b'v'
                        | b'w'
                        | b'x'
                        | b'y'
                        | b'z'
                )
        }
        MathNode::Symbol { text, .. } => matches!(
            text.as_str(),
            "α" | "ε" | "ϵ" | "η" | "ι" | "κ" | "μ" | "ν" | "π" | "ρ" | "σ" | "τ" | "υ" | "ω"
        ),
        MathNode::Styled { body, .. } => is_x_height_node(body),
        MathNode::Row(items) if items.len() == 1 => is_x_height_node(&items[0]),
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AtomClass {
    Ord,
    OpName,
    BigOp,
    Bin,
    Rel,
    Open,
    Close,
    Punct,
    Prefix,
    Inner,
}

fn classify_node(node: &MathNode) -> AtomClass {
    match node {
        MathNode::Ident(_)
        | MathNode::Number(_)
        | MathNode::Sqrt { .. }
        | MathNode::Accent { .. }
        | MathNode::Boxed(_)
        | MathNode::OverUnder { .. }
        | MathNode::UnknownCommand(_) => AtomClass::Ord,
        MathNode::Text {
            is_operator_name: true,
            ..
        } => AtomClass::OpName,
        MathNode::Text {
            is_operator_name: false,
            ..
        } => AtomClass::Ord,
        MathNode::BigOp { .. } => AtomClass::BigOp,
        MathNode::Script { base, .. } => classify_node(base),
        MathNode::Styled { body, .. } => classify_node(body),
        MathNode::Frac { .. } | MathNode::Delimited { .. } | MathNode::Matrix { .. } => {
            AtomClass::Inner
        }
        MathNode::Symbol { kind, .. } => match kind {
            OpKind::Ordinary => AtomClass::Ord,
            OpKind::Binary => AtomClass::Bin,
            OpKind::Relation => AtomClass::Rel,
            OpKind::Punctuation => AtomClass::Punct,
            OpKind::Open => AtomClass::Open,
            OpKind::Close => AtomClass::Close,
            OpKind::Prefix => AtomClass::Prefix,
        },
        MathNode::Row(_) | MathNode::Space(_) | MathNode::StyleSwitch(_) => AtomClass::Ord,
    }
}

/// Returns TeX inter-atom horizontal spacing in `em` units (simplified *The TeXbook* Table 18).
fn spacing_between(left: AtomClass, right: AtomClass, style: MathStyle) -> f32 {
    let is_script = matches!(style, MathStyle::Script | MathStyle::ScriptScript);
    let thin = 0.167;
    let med = if is_script { 0.08 } else { 0.222 };
    let thick = if is_script { 0.10 } else { 0.278 };

    match (left, right) {
        (_, AtomClass::Punct) | (_, AtomClass::Close) => 0.0,
        (AtomClass::Open, _) | (AtomClass::Prefix, _) => 0.0,
        (AtomClass::Punct, _) => {
            if is_script {
                0.08
            } else {
                thin
            }
        }
        (AtomClass::Rel, _) | (_, AtomClass::Rel) => thick,
        (AtomClass::Bin, _) | (_, AtomClass::Bin) => med,
        (AtomClass::BigOp, AtomClass::Ord | AtomClass::OpName | AtomClass::Inner) => thin,
        (AtomClass::OpName, AtomClass::Ord | AtomClass::OpName | AtomClass::Inner) => thin,
        (AtomClass::Ord | AtomClass::Close, AtomClass::OpName | AtomClass::BigOp) => thin,
        (AtomClass::Close, AtomClass::Open) => 0.05,
        _ => 0.0,
    }
}
