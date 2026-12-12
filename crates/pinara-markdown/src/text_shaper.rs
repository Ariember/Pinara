//! Backend-neutral text shaping and font metrics interface shared by GPUI preview and PDF export.
//!
//! By parameterizing [`crate::latex::MathBox`], [`crate::mermaid::MermaidCanvas`], and
//! [`crate::inline_flow`] over [`TextShaper`], both live GPUI rendering and headless PDF export
//! execute the exact same TeX math layout, 8-type Mermaid diagram layout, CJK Kinsoku inline
//! wrapping, and table column width algorithms without duplicating geometry code.

use gpui_kit::{
    Font, FontFallbacks, FontFeatures, FontStyle, FontWeight, Hsla, ShapedLine, SharedString,
    StrikethroughStyle, TextRun, UnderlineStyle, Window, px,
};

/// Measured horizontal advance and vertical typographic metrics in logical 96-DPI px.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LineMetrics {
    pub width: f32,
    pub ascent: f32,
    pub descent: f32,
}

/// Platform- and backend-neutral font request matching GPUI's `Font` semantics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontSpec {
    pub family: SharedString,
    pub fallbacks: Vec<String>,
    pub weight: FontWeight,
    pub italic: bool,
}

impl FontSpec {
    pub fn to_gpui_font(&self) -> Font {
        Font {
            family: self.family.clone(),
            features: FontFeatures::default(),
            fallbacks: if self.fallbacks.is_empty() {
                None
            } else {
                Some(FontFallbacks::from_fonts(self.fallbacks.clone()))
            },
            weight: self.weight,
            style: if self.italic {
                FontStyle::Italic
            } else {
                FontStyle::Normal
            },
        }
    }
}

/// One styled text run inside a multi-run line.
#[derive(Debug, Clone)]
pub struct TextRunSpec {
    pub text: String,
    pub font: FontSpec,
    pub color: Hsla,
    pub background: Option<Hsla>,
    pub underline: Option<UnderlineStyle>,
    pub strikethrough: Option<StrikethroughStyle>,
}

/// Shared shaping backend implemented by GPUI's live `WindowTextSystem` and by `weftleaf-pdf`.
pub trait TextShaper {
    /// Backend-specific shaped line retained verbatim from measurement to drawing.
    type Line: Clone;

    /// Shapes one or more contiguous styled runs at `font_size_px` (96-DPI logical px).
    fn shape_runs(&self, runs: &[TextRunSpec], font_size_px: f32) -> Self::Line;

    /// Returns advance width, ascent, and descent (logical px) for a previously shaped line.
    fn metrics(&self, line: &Self::Line) -> LineMetrics;

    /// Convenience helper for shaping a single un-decorated text fragment.
    fn shape_single(
        &self,
        text: &str,
        font: FontSpec,
        font_size_px: f32,
        color: Hsla,
    ) -> Self::Line {
        self.shape_runs(
            &[TextRunSpec {
                text: text.to_string(),
                font,
                color,
                background: None,
                underline: None,
                strikethrough: None,
            }],
            font_size_px,
        )
    }
}

/// Live GPUI shaping backend backed by `Window::text_system()`.
pub struct GpuiTextShaper<'a>(pub &'a Window);

impl TextShaper for GpuiTextShaper<'_> {
    type Line = Box<ShapedLine>;

    fn shape_runs(&self, runs: &[TextRunSpec], font_size_px: f32) -> Self::Line {
        let mut combined = String::new();
        let mut gpui_runs: Vec<TextRun> = Vec::with_capacity(runs.len());
        for run in runs {
            if run.text.is_empty() {
                continue;
            }
            combined.push_str(&run.text);
            let font = run.font.to_gpui_font();
            let merged = if let Some(prev) = gpui_runs.last_mut()
                && prev.font == font
                && prev.color == run.color
                && prev.background_color == run.background
                && prev.underline == run.underline
                && prev.strikethrough == run.strikethrough
            {
                prev.len += run.text.len();
                true
            } else {
                false
            };
            if !merged {
                gpui_runs.push(TextRun {
                    len: run.text.len(),
                    font,
                    color: run.color,
                    background_color: run.background,
                    underline: run.underline,
                    strikethrough: run.strikethrough,
                });
            }
        }
        if combined.is_empty() {
            return Box::new(ShapedLine::default());
        }
        Box::new(self.0.text_system().shape_line(
            SharedString::from(combined),
            px(font_size_px),
            &gpui_runs,
            None,
        ))
    }

    fn metrics(&self, line: &Self::Line) -> LineMetrics {
        LineMetrics {
            width: f32::from(line.width),
            ascent: f32::from(line.ascent),
            descent: f32::from(line.descent),
        }
    }
}
