//! Native GPUI rich inline flow layout element (`InlineFlowElement`).
//!
//! Solves GPUI's flexbox inline-wrapping limitation by shaping, measuring, and
//! wrapping mixed inline runs — CJK + Latin text, bold/italic/strikethrough/highlight,
//! rounded inline-code pills, lavender tag pills, baseline-aligned inline LaTeX math,
//! and clickable links/wikilinks — on ONE unified typographic baseline per line.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::{
    App, AvailableSpace, BorderStyle, Bounds, Corners, CursorStyle, DispatchPhase, Edges, Element,
    ElementId, FontWeight, GlobalElementId, Hitbox, HitboxBehavior, Hsla, InspectorElementId,
    LayoutId, MouseButton, MouseDownEvent, MouseUpEvent, Pixels, ShapedLine, StrikethroughStyle,
    Style, TextAlign, UnderlineStyle, Window, point, px, quad, size, transparent_black,
};

use crate::latex::{MathBox, MathStyle, layout_math_with, paint_math_box, parse_latex};
use crate::parser::Inline;
use crate::selection::{
    MarkdownSelectionController, SelectableLine, SelectableSegment, SelectableSegmentKind,
};
use crate::text_shaper::{FontSpec, GpuiTextShaper, TextRunSpec, TextShaper};
use crate::theme::MarkdownTheme;

/// Clickable action associated with an inline span (link, wikilink, tag, or inline math).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineAction {
    Link { url: String, is_external: bool },
    WikiLink { raw_target: String },
    Tag(String),
    InlineMath { latex: String, occurrence: usize },
}

pub type InlineClickHandler = Rc<dyn Fn(InlineAction, &mut Window, &mut App) + 'static>;

#[derive(Debug, Clone, Copy)]
struct SpanStyle {
    color: Hsla,
    weight: FontWeight,
    italic: bool,
    underline: Option<UnderlineStyle>,
    strikethrough: Option<StrikethroughStyle>,
    background: Option<Hsla>,
    scale: f32,
    baseline_shift_em: f32,
}

#[derive(Debug, Clone)]
enum FlowAtom {
    /// Wrappable text chunk (CJK char / word / punctuation) with optional action.
    Text {
        text: String,
        style: SpanStyle,
        action: Option<InlineAction>,
        /// Avoid starting a new line with this atom (e.g. Chinese closing punctuation `，。、；：`).
        no_line_start: bool,
    },
    /// Monospace rounded pill (`` `0` ``, `` `01` ``).
    CodePill { text: String, scale: f32 },
    /// Clickable soft lavender `#tag` pill.
    TagPill { tag: String },
    /// Superscript footnote reference badge `[^1]`.
    FootnoteBadge { label: String },
    /// Raw HTML inline pill (never executed).
    RawHtmlPill { raw: String },
    /// Baseline-aligned inline LaTeX math (`$x_1 = 000$`).
    Math { latex: String, scale: f32 },
    /// Explicit line break.
    HardBreak,
}

/// Text alignment inside an [`InlineFlowElement`] (used by table cells as well as paragraphs).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FlowAlign {
    #[default]
    Left,
    Center,
    Right,
}

pub(crate) struct PlacedItem<L = Box<ShapedLine>> {
    pub x: f32,
    pub width: f32,
    pub action: Option<InlineAction>,
    pub plain_text: String,
    pub kind: PlacedKind<L>,
}

pub(crate) enum PlacedKind<L = Box<ShapedLine>> {
    ShapedText {
        shaped: L,
        baseline_shift: f32,
    },
    Pill {
        shaped: L,
        bg: Hsla,
        hover_bg: Option<Hsla>,
        border: Option<Hsla>,
        radius: f32,
        pad_x: f32,
        pad_y: f32,
        baseline_shift: f32,
    },
    Math {
        mbox: MathBox<L>,
    },
}

pub(crate) struct VisualLine<L = Box<ShapedLine>> {
    pub y_top: f32,
    pub baseline_y: f32,
    pub height: f32,
    pub content_width: f32,
    pub items: Vec<PlacedItem<L>>,
}

pub(crate) struct FlowLayout<L = Box<ShapedLine>> {
    pub measured_width: f32,
    pub total_width: f32,
    pub total_height: f32,
    pub lines: Vec<VisualLine<L>>,
}

struct FlowLayoutCache {
    measured_width: f32,
    total_size: gpui_kit::Size<Pixels>,
    lines: Vec<VisualLine<Box<ShapedLine>>>,
}

struct HitTarget {
    bounds: Bounds<Pixels>,
    action: InlineAction,
}

/// Opaque GPUI prepaint state for [`InlineFlowElement`].
pub struct InlineFlowPrepaintState {
    hitbox: Hitbox,
    targets: Vec<HitTarget>,
    first_selection_line: Option<usize>,
}

/// Intrinsic horizontal width metrics for a sequence of inline spans (used by Markdown tables
/// to compute readable column widths without crushing unbreakable formulas or code pills).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct InlineWidthMetrics {
    /// Widest single-line extent across explicit hard-break lines if never wrapped.
    pub single_line_width: f32,
    /// Widest single unbreakable inline atom (`$...$` math, code/tag/footnote pill, or word).
    pub min_unbreakable_width: f32,
}

pub(crate) fn body_font_spec(theme: &MarkdownTheme, weight: FontWeight, italic: bool) -> FontSpec {
    FontSpec {
        family: theme.body_font_family.clone(),
        fallbacks: vec![
            "Segoe UI".to_string(),
            "Microsoft YaHei UI".to_string(),
            "Microsoft YaHei".to_string(),
        ],
        weight,
        italic,
    }
}

pub(crate) fn mono_font_spec(theme: &MarkdownTheme) -> FontSpec {
    FontSpec {
        family: theme.mono_font_family.clone(),
        fallbacks: vec!["Consolas".to_string(), "Microsoft YaHei UI".to_string()],
        weight: FontWeight::NORMAL,
        italic: false,
    }
}

/// Measures the single-line natural width and widest unbreakable atom of `inlines` using the exact
/// same font fallback chain and LaTeX box layout engine as [`InlineFlowElement`].
pub fn measure_inline_widths(
    inlines: &[Inline],
    theme: &MarkdownTheme,
    font_size: f32,
    base_color: Hsla,
    base_weight: FontWeight,
    window: &Window,
) -> InlineWidthMetrics {
    measure_inline_widths_with(
        inlines,
        theme,
        font_size,
        base_color,
        base_weight,
        &GpuiTextShaper(window),
    )
}

/// Backend-neutral inline width measurement shared between GPUI tables and PDF tables.
pub(crate) fn measure_inline_widths_with<S: TextShaper + ?Sized>(
    inlines: &[Inline],
    theme: &MarkdownTheme,
    font_size: f32,
    base_color: Hsla,
    base_weight: FontWeight,
    shaper: &S,
) -> InlineWidthMetrics {
    let mut atoms = Vec::new();
    let initial_style = SpanStyle {
        color: base_color,
        weight: base_weight,
        italic: false,
        underline: None,
        strikethrough: None,
        background: None,
        scale: 1.0,
        baseline_shift_em: 0.0,
    };
    flatten_inlines(inlines, initial_style, None, theme, &mut atoms);

    let mut max_line_w = 0.0f32;
    let mut cur_line_w = 0.0f32;
    let mut min_unbreakable = 0.0f32;

    for (atom_idx, atom) in atoms.iter().enumerate() {
        let next_is_punct = matches!(
            atoms.get(atom_idx + 1),
            Some(FlowAtom::Text {
                no_line_start: true,
                ..
            })
        );
        match atom {
            FlowAtom::HardBreak => {
                max_line_w = max_line_w.max(cur_line_w);
                cur_line_w = 0.0;
            }
            FlowAtom::Text { text, style, .. } => {
                if text.is_empty() {
                    continue;
                }
                let fs = (font_size * style.scale).max(10.0);
                let shaped = shaper.shape_runs(
                    &[TextRunSpec {
                        text: text.clone(),
                        font: body_font_spec(theme, style.weight, style.italic),
                        color: style.color,
                        background: style.background,
                        underline: style.underline,
                        strikethrough: style.strikethrough,
                    }],
                    fs,
                );
                let w = shaper.metrics(&shaped).width;
                cur_line_w += w;
                if !text.chars().all(|c| c == ' ') {
                    min_unbreakable = min_unbreakable.max(w);
                }
            }
            FlowAtom::CodePill { text, scale } => {
                let fs = (font_size * 0.87 * *scale).max(11.0);
                let shaped =
                    shaper.shape_single(text, mono_font_spec(theme), fs, theme.inline_code_text);
                let total_w = shaper.metrics(&shaped).width + 5.5 * 2.0 + 2.0 * 2.0;
                cur_line_w += total_w;
                min_unbreakable = min_unbreakable.max(total_w);
            }
            FlowAtom::TagPill { tag } => {
                let fs = (font_size * 0.82).max(11.5);
                let label = format!("#{tag}");
                let shaped = shaper.shape_single(
                    &label,
                    body_font_spec(theme, FontWeight::MEDIUM, false),
                    fs,
                    theme.tag_text,
                );
                let total_w = shaper.metrics(&shaped).width + 8.0 * 2.0 + 2.5 * 2.0;
                cur_line_w += total_w;
                min_unbreakable = min_unbreakable.max(total_w);
            }
            FlowAtom::FootnoteBadge { label } => {
                let fs = (font_size * 0.72).max(10.0);
                let shaped = shaper.shape_single(
                    label,
                    body_font_spec(theme, FontWeight::SEMIBOLD, false),
                    fs,
                    theme.link,
                );
                let total_w = shaper.metrics(&shaped).width + 4.0 * 2.0 + 1.5 * 2.0;
                cur_line_w += total_w;
                min_unbreakable = min_unbreakable.max(total_w);
            }
            FlowAtom::RawHtmlPill { raw } => {
                let fs = (font_size * 0.82).max(11.0);
                let shaped =
                    shaper.shape_single(raw, mono_font_spec(theme), fs, theme.text_secondary);
                let total_w = shaper.metrics(&shaped).width + 5.0 * 2.0 + 2.0 * 2.0;
                cur_line_w += total_w;
                min_unbreakable = min_unbreakable.max(total_w);
            }
            FlowAtom::Math { latex, scale } => {
                let ast = parse_latex(latex);
                let math_fs = (font_size * theme.math.inline_scale * *scale).max(11.0);
                let mbox = layout_math_with(&ast, math_fs, MathStyle::Text, &theme.math, shaper);
                let right_margin = if next_is_punct { 0.5 } else { 2.0 };
                let total_w = mbox.width + 2.0 + right_margin;
                cur_line_w += total_w;
                min_unbreakable = min_unbreakable.max(total_w);
            }
        }
    }

    InlineWidthMetrics {
        single_line_width: max_line_w.max(cur_line_w),
        min_unbreakable_width: min_unbreakable,
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_inline_flow_atoms<S: TextShaper + ?Sized>(
    atoms: &[FlowAtom],
    theme: &MarkdownTheme,
    font_size: f32,
    line_height_ratio: f32,
    max_width: f32,
    inline_math_clickable: bool,
    shaper: &S,
) -> FlowLayout<S::Line> {
    let wrap_limit = if max_width.is_finite() && max_width > 0.0 {
        max_width
    } else {
        100_000.0
    };

    let base_line_h = font_size * line_height_ratio;
    let base_ascent = font_size * 0.86;
    let base_descent = font_size * 0.24;

    // Measure every atomic fragment first so we can wrap accurately.
    enum MeasuredAtom<L> {
        Text {
            text: String,
            style: SpanStyle,
            action: Option<InlineAction>,
            no_line_start: bool,
            width: f32,
            ascent: f32,
            descent: f32,
        },
        Pill {
            shaped: L,
            plain_text: String,
            bg: Hsla,
            hover_bg: Option<Hsla>,
            border: Option<Hsla>,
            radius: f32,
            pad_x: f32,
            pad_y: f32,
            margin_x: f32,
            baseline_shift: f32,
            action: Option<InlineAction>,
            total_w: f32,
            ascent: f32,
            descent: f32,
        },
        Math {
            latex: String,
            occurrence: usize,
            mbox: MathBox<L>,
            left_margin: f32,
            right_margin: f32,
        },
        HardBreak,
    }

    let mut measured = Vec::with_capacity(atoms.len());
    let mut seen_math: Vec<(String, usize)> = Vec::new();
    for (atom_idx, atom) in atoms.iter().enumerate() {
        let next_is_punct = matches!(
            atoms.get(atom_idx + 1),
            Some(FlowAtom::Text {
                no_line_start: true,
                ..
            })
        );
        match atom {
            FlowAtom::HardBreak => measured.push(MeasuredAtom::HardBreak),
            FlowAtom::Text {
                text,
                style,
                action,
                no_line_start,
            } => {
                if text.is_empty() {
                    continue;
                }
                let fs = (font_size * style.scale).max(10.0);
                let shaped = shaper.shape_runs(
                    &[TextRunSpec {
                        text: text.clone(),
                        font: body_font_spec(theme, style.weight, style.italic),
                        color: style.color,
                        background: style.background,
                        underline: style.underline,
                        strikethrough: style.strikethrough,
                    }],
                    fs,
                );
                let m = shaper.metrics(&shaped);
                let shift = style.baseline_shift_em * font_size;
                measured.push(MeasuredAtom::Text {
                    text: text.clone(),
                    style: *style,
                    action: action.clone(),
                    no_line_start: *no_line_start,
                    width: m.width,
                    ascent: (m.ascent - shift).max(0.0),
                    descent: (m.descent + shift).max(0.0),
                });
            }
            FlowAtom::CodePill { text, scale } => {
                let fs = (font_size * 0.87 * *scale).max(11.0);
                let shaped =
                    shaper.shape_single(text, mono_font_spec(theme), fs, theme.inline_code_text);
                let m = shaper.metrics(&shaped);
                let pad_x = 5.5;
                let pad_y = 1.8;
                let margin_x = 2.0;
                let total_w = m.width + pad_x * 2.0 + margin_x * 2.0;
                let ascent = m.ascent + pad_y;
                let descent = m.descent + pad_y;
                measured.push(MeasuredAtom::Pill {
                    shaped,
                    plain_text: text.clone(),
                    bg: theme.inline_code_bg,
                    hover_bg: None,
                    border: Some(theme.inline_code_border),
                    radius: 4.5,
                    pad_x,
                    pad_y,
                    margin_x,
                    baseline_shift: 0.0,
                    action: None,
                    total_w,
                    ascent,
                    descent,
                });
            }
            FlowAtom::TagPill { tag } => {
                let fs = (font_size * 0.82).max(11.5);
                let label = format!("#{tag}");
                let shaped = shaper.shape_single(
                    &label,
                    body_font_spec(theme, FontWeight::MEDIUM, false),
                    fs,
                    theme.tag_text,
                );
                let m = shaper.metrics(&shaped);
                let pad_x = 8.0;
                let pad_y = 1.8;
                let margin_x = 2.5;
                let total_w = m.width + pad_x * 2.0 + margin_x * 2.0;
                let ascent = m.ascent + pad_y;
                let descent = m.descent + pad_y;
                measured.push(MeasuredAtom::Pill {
                    shaped,
                    plain_text: label,
                    bg: theme.tag_bg,
                    hover_bg: Some(theme.tag_hover_bg),
                    border: Some(theme.tag_border),
                    radius: 999.0,
                    pad_x,
                    pad_y,
                    margin_x,
                    baseline_shift: 0.0,
                    action: Some(InlineAction::Tag(tag.clone())),
                    total_w,
                    ascent,
                    descent,
                });
            }
            FlowAtom::FootnoteBadge { label } => {
                let fs = (font_size * 0.72).max(10.0);
                let shaped = shaper.shape_single(
                    label,
                    body_font_spec(theme, FontWeight::SEMIBOLD, false),
                    fs,
                    theme.link,
                );
                let m = shaper.metrics(&shaped);
                let pad_x = 4.0;
                let pad_y = 0.5;
                let margin_x = 1.5;
                let shift = -font_size * 0.30;
                let total_w = m.width + pad_x * 2.0 + margin_x * 2.0;
                let ascent = (m.ascent - shift + pad_y).max(0.0);
                let descent = (m.descent + shift + pad_y).max(0.0);
                measured.push(MeasuredAtom::Pill {
                    shaped,
                    plain_text: format!("[^{label}]"),
                    bg: theme.tag_bg,
                    hover_bg: None,
                    border: None,
                    radius: 4.0,
                    pad_x,
                    pad_y,
                    margin_x,
                    baseline_shift: shift,
                    action: None,
                    total_w,
                    ascent,
                    descent,
                });
            }
            FlowAtom::RawHtmlPill { raw } => {
                let fs = (font_size * 0.82).max(11.0);
                let shaped =
                    shaper.shape_single(raw, mono_font_spec(theme), fs, theme.text_secondary);
                let m = shaper.metrics(&shaped);
                let pad_x = 5.0;
                let pad_y = 1.5;
                let margin_x = 2.0;
                let total_w = m.width + pad_x * 2.0 + margin_x * 2.0;
                let ascent = m.ascent + pad_y;
                let descent = m.descent + pad_y;
                measured.push(MeasuredAtom::Pill {
                    shaped,
                    plain_text: raw.clone(),
                    bg: theme.surface_subtle,
                    hover_bg: None,
                    border: Some(theme.border),
                    radius: 4.0,
                    pad_x,
                    pad_y,
                    margin_x,
                    baseline_shift: 0.0,
                    action: None,
                    total_w,
                    ascent,
                    descent,
                });
            }
            FlowAtom::Math { latex, scale } => {
                let key = latex.trim();
                let occurrence = if let Some((_, count)) =
                    seen_math.iter_mut().find(|(k, _)| k.as_str() == key)
                {
                    let idx = *count;
                    *count += 1;
                    idx
                } else {
                    seen_math.push((key.to_string(), 1));
                    0
                };
                let ast = parse_latex(latex);
                let math_fs = (font_size * theme.math.inline_scale * *scale).max(11.0);
                let mbox = layout_math_with(&ast, math_fs, MathStyle::Text, &theme.math, shaper);
                measured.push(MeasuredAtom::Math {
                    latex: latex.clone(),
                    occurrence,
                    mbox,
                    left_margin: 2.0,
                    right_margin: if next_is_punct { 0.5 } else { 2.0 },
                });
            }
        }
    }

    // Greedy line wrapper with CJK Kinsoku protection + adjacent text run coalescing.
    let mut raw_lines: Vec<Vec<MeasuredAtom<S::Line>>> = vec![Vec::new()];
    let mut line_w = 0.0f32;

    for atom in measured {
        if matches!(atom, MeasuredAtom::HardBreak) {
            raw_lines.push(Vec::new());
            line_w = 0.0;
            continue;
        }

        let (atom_w, is_whitespace_only, no_line_start) = match &atom {
            MeasuredAtom::Text {
                text,
                width,
                no_line_start,
                ..
            } => (*width, text.chars().all(|c| c == ' '), *no_line_start),
            MeasuredAtom::Pill { total_w, .. } => (*total_w, false, false),
            MeasuredAtom::Math {
                mbox,
                left_margin,
                right_margin,
                ..
            } => (mbox.width + *left_margin + *right_margin, false, false),
            MeasuredAtom::HardBreak => (0.0, false, false),
        };

        let Some(current_line) = raw_lines.last_mut() else {
            continue;
        };
        if current_line.is_empty() && is_whitespace_only {
            continue;
        }

        // Kinsoku: allow fullwidth CJK closing punctuation (~1.0em) to hang slightly rather than starting a line.
        let limit = if no_line_start {
            wrap_limit + font_size * 1.08
        } else {
            wrap_limit
        };

        if !current_line.is_empty() && line_w + atom_w > limit {
            raw_lines.push(Vec::new());
            line_w = 0.0;
            if is_whitespace_only {
                continue;
            }
        }

        if let Some(last_line) = raw_lines.last_mut() {
            last_line.push(atom);
        }
        line_w += atom_w;
    }

    // Trim trailing whitespace-only atom on each line and coalesce adjacent same-scale text runs.
    let mut visual_lines = Vec::with_capacity(raw_lines.len());
    let mut y_cursor = 0.0f32;
    let mut widest_line = 0.0f32;

    for mut line_atoms in raw_lines {
        while let Some(MeasuredAtom::Text { text, .. }) = line_atoms.last() {
            if text.chars().all(|c| c == ' ') {
                line_atoms.pop();
            } else {
                break;
            }
        }

        let mut max_ascent = base_ascent;
        let mut max_descent = base_descent;
        for a in &line_atoms {
            match a {
                MeasuredAtom::Text {
                    ascent, descent, ..
                }
                | MeasuredAtom::Pill {
                    ascent, descent, ..
                } => {
                    max_ascent = max_ascent.max(*ascent);
                    max_descent = max_descent.max(*descent);
                }
                MeasuredAtom::Math { mbox, .. } => {
                    max_ascent = max_ascent.max(mbox.ascent + 2.0);
                    max_descent = max_descent.max(mbox.descent + 2.0);
                }
                MeasuredAtom::HardBreak => {}
            }
        }

        let natural_h = max_ascent + max_descent;
        let extra_leading = (base_line_h - natural_h).max(4.0);
        let line_h = natural_h + extra_leading;
        let baseline_y = y_cursor + extra_leading * 0.5 + max_ascent;

        let mut placed = Vec::new();
        let mut x = 0.0f32;

        // Coalesce consecutive Text atoms that share identical font_size, baseline_shift, and action.
        let mut idx = 0;
        while idx < line_atoms.len() {
            match &line_atoms[idx] {
                MeasuredAtom::Text {
                    style: first_style,
                    action: first_action,
                    ..
                } => {
                    let group_scale = first_style.scale;
                    let group_shift = first_style.baseline_shift_em;
                    let group_action = first_action.clone();

                    let mut runs: Vec<TextRunSpec> = Vec::new();
                    let mut j = idx;
                    while j < line_atoms.len() {
                        if let MeasuredAtom::Text {
                            text,
                            style,
                            action,
                            ..
                        } = &line_atoms[j]
                            && (style.scale - group_scale).abs() < 0.001
                            && (style.baseline_shift_em - group_shift).abs() < 0.001
                            && *action == group_action
                        {
                            let font = body_font_spec(theme, style.weight, style.italic);
                            let merged = if let Some(prev) = runs.last_mut()
                                && prev.font == font
                                && prev.color == style.color
                                && prev.background == style.background
                                && prev.underline == style.underline
                                && prev.strikethrough == style.strikethrough
                            {
                                prev.text.push_str(text);
                                true
                            } else {
                                false
                            };
                            if !merged {
                                runs.push(TextRunSpec {
                                    text: text.clone(),
                                    font,
                                    color: style.color,
                                    background: style.background,
                                    underline: style.underline,
                                    strikethrough: style.strikethrough,
                                });
                            }
                            j += 1;
                        } else {
                            break;
                        }
                    }

                    let fs = (font_size * group_scale).max(10.0);
                    let plain_text: String = runs.iter().map(|r| r.text.as_str()).collect();
                    let shaped = shaper.shape_runs(&runs, fs);
                    let w = shaper.metrics(&shaped).width;
                    placed.push(PlacedItem {
                        x,
                        width: w,
                        action: group_action,
                        plain_text,
                        kind: PlacedKind::ShapedText {
                            shaped,
                            baseline_shift: group_shift * font_size,
                        },
                    });
                    x += w;
                    idx = j;
                }
                _ => {
                    let atom = std::mem::replace(&mut line_atoms[idx], MeasuredAtom::HardBreak);
                    match atom {
                        MeasuredAtom::Pill {
                            shaped,
                            plain_text,
                            bg,
                            hover_bg,
                            border,
                            radius,
                            pad_x,
                            pad_y,
                            margin_x,
                            baseline_shift,
                            action,
                            total_w,
                            ..
                        } => {
                            let pill_w = total_w - margin_x * 2.0;
                            placed.push(PlacedItem {
                                x: x + margin_x,
                                width: pill_w,
                                action,
                                plain_text,
                                kind: PlacedKind::Pill {
                                    shaped,
                                    bg,
                                    hover_bg,
                                    border,
                                    radius,
                                    pad_x,
                                    pad_y,
                                    baseline_shift,
                                },
                            });
                            x += total_w;
                        }
                        MeasuredAtom::Math {
                            latex,
                            occurrence,
                            mbox,
                            left_margin,
                            right_margin,
                        } => {
                            let w = mbox.width;
                            let plain_text = format!("${latex}$");
                            placed.push(PlacedItem {
                                x: x + left_margin,
                                width: w,
                                action: inline_math_clickable
                                    .then_some(InlineAction::InlineMath { latex, occurrence }),
                                plain_text,
                                kind: PlacedKind::Math { mbox },
                            });
                            x += w + left_margin + right_margin;
                        }
                        _ => {}
                    }
                    idx += 1;
                }
            }
        }

        widest_line = widest_line.max(x);
        visual_lines.push(VisualLine {
            y_top: y_cursor,
            baseline_y,
            height: line_h,
            content_width: x,
            items: placed,
        });
        y_cursor += line_h;
    }

    let final_w = if max_width.is_finite() && max_width > 0.0 {
        widest_line.min(max_width).ceil()
    } else {
        widest_line.ceil()
    };
    let final_h = y_cursor.max(base_line_h).ceil();

    FlowLayout {
        measured_width: max_width,
        total_width: final_w,
        total_height: final_h,
        lines: visual_lines,
    }
}

/// Custom GPUI [`Element`] implementing true inline text + pill + LaTeX math flow with CJK wrapping.
pub struct InlineFlowElement {
    id: ElementId,
    atoms: Vec<FlowAtom>,
    theme: MarkdownTheme,
    font_size: f32,
    line_height_ratio: f32,
    base_weight: FontWeight,
    base_color: Hsla,
    align: FlowAlign,
    inline_math_clickable: bool,
    on_click: Option<InlineClickHandler>,
    selection: Option<MarkdownSelectionController>,
    separator_after: &'static str,
    cache: Rc<RefCell<Option<FlowLayoutCache>>>,
}

impl InlineFlowElement {
    pub fn new(
        id: impl Into<ElementId>,
        inlines: &[Inline],
        theme: &MarkdownTheme,
        font_size: f32,
        base_color: Hsla,
        base_weight: FontWeight,
        on_click: Option<InlineClickHandler>,
    ) -> Self {
        let mut atoms = Vec::new();
        let initial_style = SpanStyle {
            color: base_color,
            weight: base_weight,
            italic: false,
            underline: None,
            strikethrough: None,
            background: None,
            scale: 1.0,
            baseline_shift_em: 0.0,
        };
        flatten_inlines(inlines, initial_style, None, theme, &mut atoms);

        Self {
            id: id.into(),
            atoms,
            theme: theme.clone(),
            font_size,
            line_height_ratio: theme.line_height_ratio,
            base_weight,
            base_color,
            align: FlowAlign::Left,
            inline_math_clickable: false,
            on_click,
            selection: None,
            separator_after: "\n",
            cache: Rc::new(RefCell::new(None)),
        }
    }

    pub fn with_line_height(mut self, ratio: f32) -> Self {
        self.line_height_ratio = ratio;
        self
    }

    pub fn with_align(mut self, align: FlowAlign) -> Self {
        self.align = align;
        self
    }

    /// Enables emitting [`InlineAction::InlineMath`] when clicking rendered `$...$` spans.
    pub fn with_inline_math_click(mut self, enabled: bool) -> Self {
        self.inline_math_clickable = enabled;
        self
    }

    /// Attaches a [`MarkdownSelectionController`] for native rendered-text selection & copy.
    pub fn with_selection(mut self, selection: Option<MarkdownSelectionController>) -> Self {
        self.selection = selection;
        self
    }

    /// Sets the separator appended after the final visual line of this flow when copied as part
    /// of a multi-block selection (default `"\n"`, or `"\t"` between sibling table cells).
    pub fn with_separator_after(mut self, sep: &'static str) -> Self {
        self.separator_after = sep;
        self
    }

    fn compute_layout(&self, max_width: f32, window: &Window) -> FlowLayoutCache {
        let computed = compute_inline_flow_atoms(
            &self.atoms,
            &self.theme,
            self.font_size,
            self.line_height_ratio,
            max_width,
            self.inline_math_clickable,
            &GpuiTextShaper(window),
        );
        FlowLayoutCache {
            measured_width: computed.measured_width,
            total_size: size(px(computed.total_width), px(computed.total_height)),
            lines: computed.lines,
        }
    }
}

impl Element for InlineFlowElement {
    type RequestLayoutState = ();
    type PrepaintState = InlineFlowPrepaintState;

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
        _cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let cache = self.cache.clone();
        // Capture lightweight snapshot for measure callback.
        let atoms = self.atoms.clone();
        let theme = self.theme.clone();
        let font_size = self.font_size;
        let line_height_ratio = self.line_height_ratio;
        let base_weight = self.base_weight;
        let base_color = self.base_color;
        let align = self.align;
        let inline_math_clickable = self.inline_math_clickable;
        let id = self.id.clone();

        let mut style = Style::default();
        style.size.width = gpui_kit::relative(1.0).into();

        let layout_id = window.request_measured_layout(
            style,
            move |known_dims, available_space, window, _cx| {
                let max_w = known_dims
                    .width
                    .or(match available_space.width {
                        AvailableSpace::Definite(w) => Some(w),
                        _ => None,
                    })
                    .map(f32::from)
                    .unwrap_or(f32::INFINITY);

                if let Some(existing) = cache.borrow().as_ref()
                    && ((existing.measured_width - max_w).abs() < 0.5
                        || (!existing.measured_width.is_finite() && !max_w.is_finite()))
                {
                    return existing.total_size;
                }

                let helper = InlineFlowElement {
                    id: id.clone(),
                    atoms: atoms.clone(),
                    theme: theme.clone(),
                    font_size,
                    line_height_ratio,
                    base_weight,
                    base_color,
                    align,
                    inline_math_clickable,
                    on_click: None,
                    selection: None,
                    separator_after: "\n",
                    cache: cache.clone(),
                };
                let computed = helper.compute_layout(max_w, window);
                let out_size = computed.total_size;
                *cache.borrow_mut() = Some(computed);
                out_size
            },
        );

        (layout_id, ())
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
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let mut targets = Vec::new();

        // Ensure layout exists at the actual painted width.
        let actual_w = f32::from(bounds.size.width);
        let needs_relayout = self
            .cache
            .borrow()
            .as_ref()
            .is_none_or(|c| (c.measured_width - actual_w).abs() > 1.5 && actual_w > 20.0);
        if needs_relayout {
            let computed = self.compute_layout(actual_w, window);
            *self.cache.borrow_mut() = Some(computed);
        }

        let mut first_selection_line = None;
        if let Some(layout) = self.cache.borrow().as_ref() {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let bw = f32::from(bounds.size.width);
            let block_id = self.selection.as_ref().map(|s| s.next_block_id());
            let total_lines = layout.lines.len();

            for (line_idx, line) in layout.lines.iter().enumerate() {
                let align_dx = match self.align {
                    FlowAlign::Left => 0.0,
                    FlowAlign::Center => ((bw - line.content_width) * 0.5).max(0.0),
                    FlowAlign::Right => (bw - line.content_width).max(0.0),
                };
                let mut plain_text = String::new();
                let mut segments = Vec::new();

                for item in &line.items {
                    let item_x = ox + align_dx + item.x;
                    if let Some(action) = &item.action {
                        let rect = Bounds::new(
                            point(px(item_x), px(oy + line.y_top)),
                            size(px(item.width), px(line.height)),
                        );
                        targets.push(HitTarget {
                            bounds: rect,
                            action: action.clone(),
                        });
                    }

                    if self.selection.is_some() && !item.plain_text.is_empty() {
                        let byte_start = plain_text.len();
                        plain_text.push_str(&item.plain_text);
                        let byte_end = plain_text.len();
                        let kind = match &item.kind {
                            PlacedKind::ShapedText { shaped, .. } => {
                                let mut stops = Vec::with_capacity(item.plain_text.len() + 1);
                                for (b, _) in item.plain_text.char_indices() {
                                    stops.push((b, item_x + f32::from(shaped.x_for_index(b))));
                                }
                                stops.push((
                                    item.plain_text.len(),
                                    item_x + f32::from(shaped.x_for_index(item.plain_text.len())),
                                ));
                                SelectableSegmentKind::Shaped(stops)
                            }
                            PlacedKind::Pill { shaped, pad_x, .. } => {
                                let text_x = item_x + *pad_x;
                                let mut stops = Vec::with_capacity(item.plain_text.len() + 1);
                                for (b, _) in item.plain_text.char_indices() {
                                    stops.push((b, text_x + f32::from(shaped.x_for_index(b))));
                                }
                                stops.push((
                                    item.plain_text.len(),
                                    text_x + f32::from(shaped.x_for_index(item.plain_text.len())),
                                ));
                                SelectableSegmentKind::Shaped(stops)
                            }
                            PlacedKind::Math { .. } => SelectableSegmentKind::Atomic,
                        };
                        segments.push(SelectableSegment {
                            x_left: item_x,
                            x_right: item_x + item.width,
                            byte_start,
                            byte_end,
                            kind,
                        });
                    }
                }

                if let (Some(sel), Some(bid)) = (&self.selection, block_id) {
                    let is_last = line_idx + 1 == total_lines;
                    let sep = if is_last { self.separator_after } else { "" };
                    let recorded = sel.push_line(SelectableLine {
                        block_id: bid,
                        y_top: oy + line.y_top,
                        y_bottom: oy + line.y_top + line.height,
                        plain_text,
                        separator_after: sep,
                        segments,
                    });
                    if first_selection_line.is_none() {
                        first_selection_line = Some(recorded);
                    }
                }
            }
        }

        InlineFlowPrepaintState {
            hitbox,
            targets,
            first_selection_line,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let hitbox = &prepaint.hitbox;
        let targets = &prepaint.targets;
        let mouse_pos = window.mouse_position();
        let is_hovered_box = hitbox.is_hovered(window);
        let hovered_action = if is_hovered_box {
            targets
                .iter()
                .find(|t| t.bounds.contains(&mouse_pos))
                .map(|t| t.action.clone())
        } else {
            None
        };

        if matches!(
            hovered_action,
            Some(InlineAction::Link { .. } | InlineAction::WikiLink { .. } | InlineAction::Tag(_))
        ) {
            window.set_cursor_style(CursorStyle::PointingHand, hitbox);
        } else if is_hovered_box && (self.inline_math_clickable || self.selection.is_some()) {
            window.set_cursor_style(CursorStyle::IBeam, hitbox);
        }

        if let Some(layout) = self.cache.borrow().as_ref() {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let bw = f32::from(bounds.size.width);
            let sel_bg = self
                .theme
                .link
                .opacity(if self.theme.is_dark { 0.34 } else { 0.22 });

            for (line_idx, line) in layout.lines.iter().enumerate() {
                let align_dx = match self.align {
                    FlowAlign::Left => 0.0,
                    FlowAlign::Center => ((bw - line.content_width) * 0.5).max(0.0),
                    FlowAlign::Right => (bw - line.content_width).max(0.0),
                };
                let line_baseline_y = oy + line.baseline_y;

                if let (Some(sel), Some(first_idx)) =
                    (&self.selection, prepaint.first_selection_line)
                    && let Some((sx1, sx2)) = sel.highlight_x_range(first_idx + line_idx)
                {
                    let sel_rect = Bounds::new(
                        point(px(sx1), px(oy + line.y_top)),
                        size(px((sx2 - sx1).max(2.0)), px(line.height)),
                    );
                    window.paint_quad(quad(
                        sel_rect,
                        Corners::all(px(2.0)),
                        sel_bg,
                        Edges::all(px(0.0)),
                        transparent_black(),
                        BorderStyle::Solid,
                    ));
                }

                for item in &line.items {
                    let item_x = ox + align_dx + item.x;
                    let item_hovered = hovered_action.is_some() && item.action == hovered_action;

                    match &item.kind {
                        PlacedKind::ShapedText {
                            shaped,
                            baseline_shift,
                        } => {
                            let bl_y = line_baseline_y + *baseline_shift;
                            if item_hovered
                                && matches!(
                                    item.action,
                                    Some(InlineAction::Link { .. } | InlineAction::WikiLink { .. })
                                )
                            {
                                let hover_rect = Bounds::new(
                                    point(
                                        px(item_x - 2.0),
                                        px(bl_y - f32::from(shaped.ascent) - 1.5),
                                    ),
                                    size(
                                        px(item.width + 4.0),
                                        px(f32::from(shaped.ascent + shaped.descent) + 3.0),
                                    ),
                                );
                                window.paint_quad(quad(
                                    hover_rect,
                                    Corners::all(px(4.0)),
                                    self.theme.wikilink_hover_bg,
                                    Edges::all(px(0.0)),
                                    transparent_black(),
                                    BorderStyle::Solid,
                                ));
                            }

                            let lh = shaped.ascent + shaped.descent;
                            let origin = point(px(item_x), px(bl_y) - shaped.ascent);
                            let _ = shaped.paint_background(
                                origin,
                                lh,
                                TextAlign::Left,
                                None,
                                window,
                                cx,
                            );
                            let _ = shaped.paint(origin, lh, TextAlign::Left, None, window, cx);
                        }
                        PlacedKind::Pill {
                            shaped,
                            bg,
                            hover_bg,
                            border,
                            radius,
                            pad_x,
                            pad_y,
                            baseline_shift,
                        } => {
                            let bl_y = line_baseline_y + *baseline_shift;
                            let text_h = f32::from(shaped.ascent + shaped.descent);
                            let pill_h = text_h + pad_y * 2.0;
                            let pill_top = bl_y - f32::from(shaped.ascent) - pad_y;
                            let pill_rect = Bounds::new(
                                point(px(item_x), px(pill_top)),
                                size(px(item.width), px(pill_h)),
                            );
                            let fill = if item_hovered {
                                hover_bg.unwrap_or(*bg)
                            } else {
                                *bg
                            };
                            let (bw_px, bc) = match border {
                                Some(c) => (1.0, *c),
                                None => (0.0, transparent_black()),
                            };
                            let clamped_radius = radius.min(pill_h * 0.5).min(item.width * 0.5);
                            window.paint_quad(quad(
                                pill_rect,
                                Corners::all(px(clamped_radius)),
                                fill,
                                Edges::all(px(bw_px)),
                                bc,
                                BorderStyle::Solid,
                            ));
                            let lh = shaped.ascent + shaped.descent;
                            let text_origin = point(px(item_x + pad_x), px(bl_y) - shaped.ascent);
                            let _ =
                                shaped.paint(text_origin, lh, TextAlign::Left, None, window, cx);
                        }
                        PlacedKind::Math { mbox } => {
                            paint_math_box(mbox, px(item_x), px(line_baseline_y), window, cx);
                        }
                    }
                }
            }
        }

        // Wire interactive mouse clicks for links, wikilinks, and tags.
        if let Some(handler) = self.on_click.clone()
            && !targets.is_empty()
        {
            if self.selection.is_none() {
                let targets_down = Rc::new(
                    targets
                        .iter()
                        .map(|t| (t.bounds, t.action.clone()))
                        .collect::<Vec<_>>(),
                );
                let hitbox_down = hitbox.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble
                        && event.button == MouseButton::Left
                        && hitbox_down.is_hovered(window)
                        && targets_down
                            .iter()
                            .any(|(b, _)| b.contains(&event.position))
                    {
                        cx.stop_propagation();
                    }
                });
            }

            let targets_up = Rc::new(
                targets
                    .iter()
                    .map(|t| (t.bounds, t.action.clone()))
                    .collect::<Vec<_>>(),
            );
            let hitbox_up = hitbox.clone();
            let sel_for_up = self.selection.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble
                    && event.button == MouseButton::Left
                    && hitbox_up.is_hovered(window)
                    && !sel_for_up.as_ref().is_some_and(|s| s.did_drag())
                    && let Some((_, action)) =
                        targets_up.iter().find(|(b, _)| b.contains(&event.position))
                {
                    cx.stop_propagation();
                    handler(action.clone(), window, cx);
                }
            });
        }
    }
}

fn flatten_inlines(
    inlines: &[Inline],
    style: SpanStyle,
    action: Option<InlineAction>,
    theme: &MarkdownTheme,
    out: &mut Vec<FlowAtom>,
) {
    for inline in inlines {
        match inline {
            Inline::Text(text) => push_segmented_text(text, style, action.clone(), out),
            Inline::SoftBreak => push_segmented_text(" ", style, action.clone(), out),
            Inline::HardBreak => out.push(FlowAtom::HardBreak),
            Inline::Strong(children) => {
                let mut next = style;
                next.weight = FontWeight::BOLD;
                flatten_inlines(children, next, action.clone(), theme, out);
            }
            Inline::Emphasis(children) => {
                let mut next = style;
                next.italic = true;
                flatten_inlines(children, next, action.clone(), theme, out);
            }
            Inline::Strikethrough(children) => {
                let mut next = style;
                next.color = theme.text_secondary;
                next.strikethrough = Some(StrikethroughStyle {
                    thickness: px(1.0),
                    color: Some(theme.text_secondary),
                });
                flatten_inlines(children, next, action.clone(), theme, out);
            }
            Inline::Highlight(children) => {
                let mut next = style;
                next.background = Some(theme.mark_highlight_bg);
                flatten_inlines(children, next, action.clone(), theme, out);
            }
            Inline::Superscript(children) => {
                let mut next = style;
                next.scale *= 0.75;
                next.baseline_shift_em -= 0.30;
                flatten_inlines(children, next, action.clone(), theme, out);
            }
            Inline::Subscript(children) => {
                let mut next = style;
                next.scale *= 0.75;
                next.baseline_shift_em += 0.18;
                flatten_inlines(children, next, action.clone(), theme, out);
            }
            Inline::InlineCode(code) => out.push(FlowAtom::CodePill {
                text: code.clone(),
                scale: style.scale,
            }),
            Inline::Math(latex) => out.push(FlowAtom::Math {
                latex: latex.clone(),
                scale: style.scale,
            }),
            Inline::Link {
                url,
                inlines,
                is_external,
                ..
            } => {
                let mut next = style;
                next.color = theme.link;
                next.underline = Some(UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(theme.link_underline),
                    wavy: false,
                });
                let link_action = Some(InlineAction::Link {
                    url: url.clone(),
                    is_external: *is_external,
                });
                if inlines.is_empty() {
                    push_segmented_text(url, next, link_action.clone(), out);
                } else {
                    flatten_inlines(inlines, next, link_action.clone(), theme, out);
                }
                if *is_external {
                    let mut arrow_style = next;
                    arrow_style.scale *= 0.78;
                    arrow_style.underline = None;
                    arrow_style.color = theme.text_muted;
                    push_segmented_text("↗", arrow_style, link_action, out);
                }
            }
            Inline::WikiLink {
                raw_target,
                display,
                ..
            } => {
                let mut next = style;
                next.color = theme.link;
                next.underline = Some(UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(theme.link_underline),
                    wavy: false,
                });
                let wiki_action = Some(InlineAction::WikiLink {
                    raw_target: raw_target.clone(),
                });
                push_segmented_text(display, next, wiki_action, out);
            }
            Inline::Tag(tag) => out.push(FlowAtom::TagPill { tag: tag.clone() }),
            Inline::FootnoteRef(label) => {
                out.push(FlowAtom::FootnoteBadge {
                    label: label.clone(),
                });
            }
            Inline::RawHtml(raw) => out.push(FlowAtom::RawHtmlPill { raw: raw.clone() }),
            // Images & embeds are rendered as dedicated media figures outside the inline flow.
            Inline::Image { .. } | Inline::WikiEmbed { .. } => {}
        }
    }
}

/// Splits text into line-wrappable CJK characters, Latin words, spaces, and Kinsoku punctuation.
fn push_segmented_text(
    text: &str,
    style: SpanStyle,
    action: Option<InlineAction>,
    out: &mut Vec<FlowAtom>,
) {
    let mut chars = text.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        if ch.is_whitespace() {
            let mut end = start + ch.len_utf8();
            while let Some(&(next_i, next_c)) = chars.peek() {
                if next_c.is_whitespace() {
                    end = next_i + next_c.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            out.push(FlowAtom::Text {
                text: " ".to_string(),
                style,
                action: action.clone(),
                no_line_start: false,
            });
            let _ = end;
            continue;
        }

        if is_cjk_char(ch) {
            out.push(FlowAtom::Text {
                text: ch.to_string(),
                style,
                action: action.clone(),
                no_line_start: is_no_line_start_punct(ch),
            });
            continue;
        }

        if is_no_line_start_punct(ch) {
            out.push(FlowAtom::Text {
                text: ch.to_string(),
                style,
                action: action.clone(),
                no_line_start: true,
            });
            continue;
        }

        // Accumulate contiguous non-CJK word characters (breaking cleanly on `/` or `-` for long URLs).
        let mut end = start + ch.len_utf8();
        let mut char_count = 1usize;
        while let Some(&(next_i, next_c)) = chars.peek() {
            if next_c.is_whitespace() || is_cjk_char(next_c) || is_no_line_start_punct(next_c) {
                break;
            }
            // Allow breaking very long tokens (e.g. long URLs / identifiers) every ~24 chars.
            if char_count >= 24 {
                break;
            }
            end = next_i + next_c.len_utf8();
            char_count += 1;
            chars.next();
            if matches!(next_c, '/' | '-' | '_') && char_count >= 6 {
                break;
            }
        }
        out.push(FlowAtom::Text {
            text: text[start..end].to_string(),
            style,
            action: action.clone(),
            no_line_start: false,
        });
    }
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3000..=0x303F
            | 0x3040..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
    )
}

fn is_no_line_start_punct(ch: char) -> bool {
    matches!(
        ch,
        '，' | '。'
            | '、'
            | '；'
            | '：'
            | '！'
            | '？'
            | '）'
            | '》'
            | '】'
            | '」'
            | '』'
            | '”'
            | '’'
            | '…'
            | ','
            | '.'
            | ';'
            | ':'
            | '!'
            | '?'
            | ')'
            | ']'
            | '}'
    )
}
