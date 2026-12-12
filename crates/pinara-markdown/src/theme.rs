//! Complete visual design system for `pinara-markdown`.
//!
//! Designed around an editorial, scholarly aesthetic ("笺织 · Paper & Ink"):
//! crisp paper-white / warm-charcoal surfaces, harmonious typographic scale,
//! soft lavender metadata pills, pastel tinted callout families, authentic TeX
//! math styling, and custom-crafted code syntax highlight palettes.

use gpui_kit::{FontWeight, Hsla, SharedString, rgb, rgba};

/// Unified corner-radius scale shared by the Markdown kit and the Weftleaf
/// desktop shell, so every rounded rectangle sits on the same soft geometry.
///
/// Nested surfaces follow the concentric rule `inner = outer - padding`:
/// a [`MD`] track with 2px padding holds [`SM`] segments, an [`XL`] dialog
/// holds [`LG`] cards, and so on.
pub mod radius {
    use gpui_kit::{Pixels, px};

    /// Inline chips: keyboard hints, inline code, language badges, checkboxes.
    pub const XS: Pixels = px(6.0);
    /// Interactive controls: buttons, list/tree rows, segmented thumbs, chips.
    pub const SM: Pixels = px(8.0);
    /// Control containers: inputs, segmented tracks, steppers, notice bars.
    pub const MD: Pixels = px(10.0);
    /// Content surfaces: cards, settings groups, code/Mermaid blocks, tables.
    pub const LG: Pixels = px(12.0);
    /// Floating surfaces: dialogs, command palette, search and link popovers.
    pub const XL: Pixels = px(16.0);
}

/// Semantic callout category matching Obsidian & GitHub admonition families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CalloutKind {
    Abstract,
    Tip,
    Note,
    Success,
    Question,
    Warning,
    Danger,
    Example,
    Quote,
}

impl CalloutKind {
    /// Resolves an Obsidian/GFM callout keyword (case-insensitive) to a semantic kind.
    pub fn from_keyword(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "abstract" | "summary" | "tldr" | "problem" | "题目" | "摘要" => Self::Abstract,
            "tip" | "hint" | "important" | "核心" | "核心操作" | "技巧" | "提示" => {
                Self::Tip
            }
            "note" | "info" | "todo" | "备注" | "说明" | "信息" => Self::Note,
            "success" | "check" | "done" | "结论" | "答案" | "完成" => Self::Success,
            "question" | "help" | "faq" | "问题" | "思考" => Self::Question,
            "warning" | "caution" | "attention" | "注意" | "警告" => Self::Warning,
            "failure" | "fail" | "missing" | "danger" | "error" | "bug" | "危险" | "错误" => {
                Self::Danger
            }
            "example" | "例题" | "示例" => Self::Example,
            "quote" | "cite" | "引用" => Self::Quote,
            _ => Self::Note,
        }
    }

    pub fn default_title(self) -> &'static str {
        match self {
            Self::Abstract => pinara_core::tr!("editor.markdown.callout_abstract"),
            Self::Tip => pinara_core::tr!("editor.markdown.callout_tip"),
            Self::Note => pinara_core::tr!("editor.markdown.callout_note"),
            Self::Success => pinara_core::tr!("editor.markdown.callout_success"),
            Self::Question => pinara_core::tr!("editor.markdown.callout_question"),
            Self::Warning => pinara_core::tr!("editor.markdown.callout_warning"),
            Self::Danger => pinara_core::tr!("editor.markdown.callout_danger"),
            Self::Example => pinara_core::tr!("editor.markdown.callout_example"),
            Self::Quote => pinara_core::tr!("editor.markdown.callout_quote"),
        }
    }
}

/// Colors for a single callout family.
#[derive(Debug, Clone, Copy)]
pub struct CalloutColors {
    pub bg: Hsla,
    pub border: Hsla,
    pub title: Hsla,
    pub icon: Hsla,
}

/// Syntax highlighting color tokens ("Weftleaf Ink" / "Weftleaf Night").
#[derive(Debug, Clone, Copy)]
pub struct SyntaxTheme {
    pub plain: Hsla,
    pub keyword: Hsla,
    pub ty: Hsla,
    pub function: Hsla,
    pub string: Hsla,
    pub number: Hsla,
    pub comment: Hsla,
    pub macro_attr: Hsla,
    pub operator: Hsla,
    pub punctuation: Hsla,
    pub property: Hsla,
    pub tag: Hsla,
    pub lifetime: Hsla,
    pub diff_add: Hsla,
    pub diff_del: Hsla,
    pub diff_hunk: Hsla,
}

impl SyntaxTheme {
    pub fn light() -> Self {
        Self {
            plain: rgb(0x24292F).into(),
            keyword: rgb(0x7C3AED).into(),
            ty: rgb(0x0E7490).into(),
            function: rgb(0x2563EB).into(),
            string: rgb(0x0F766E).into(),
            number: rgb(0xC2410C).into(),
            comment: rgb(0x768290).into(),
            macro_attr: rgb(0xB45309).into(),
            operator: rgb(0x525F70).into(),
            punctuation: rgb(0x667385).into(),
            property: rgb(0x0369A1).into(),
            tag: rgb(0x15803D).into(),
            lifetime: rgb(0xBE123C).into(),
            diff_add: rgb(0x15803D).into(),
            diff_del: rgb(0xBE123C).into(),
            diff_hunk: rgb(0x6D28D9).into(),
        }
    }

    pub fn dark() -> Self {
        Self {
            plain: rgb(0xD8DEE9).into(),
            keyword: rgb(0xC099FF).into(),
            ty: rgb(0x56D4DD).into(),
            function: rgb(0x7AA2F7).into(),
            string: rgb(0x8BD5A0).into(),
            number: rgb(0xFF9E64).into(),
            comment: rgb(0x6B7894).into(),
            macro_attr: rgb(0xE0AF68).into(),
            operator: rgb(0x94A3B8).into(),
            punctuation: rgb(0x7E8BA3).into(),
            property: rgb(0x7DCFFF).into(),
            tag: rgb(0xF7768E).into(),
            lifetime: rgb(0xF7768E).into(),
            diff_add: rgb(0x73DACA).into(),
            diff_del: rgb(0xF7768E).into(),
            diff_hunk: rgb(0xBB9AF7).into(),
        }
    }
}

/// Math typesetting styling tokens.
#[derive(Debug, Clone)]
pub struct MathTheme {
    /// Serif/OpenType Math font family for Latin variables, operators & numerals.
    pub math_font_family: SharedString,
    /// Upright font family for CJK text and `\text{...}` fragments inside formulas.
    pub text_font_family: SharedString,
    /// Monospace font family for `\mathtt{...}`.
    pub mono_font_family: SharedString,
    /// Ink color for formulas.
    pub color: Hsla,
    /// Muted color for fallback/unknown commands.
    pub error_color: Hsla,
    /// Border color for `\boxed{...}` frames.
    pub box_border: Hsla,
    /// Base display-mode font size (px).
    pub display_font_size: f32,
    /// Inline-mode font size multiplier relative to surrounding text.
    pub inline_scale: f32,
}

/// Mermaid native GPU diagram color & typography tokens.
#[derive(Debug, Clone)]
pub struct MermaidTheme {
    pub is_dark: bool,
    pub font_family: SharedString,
    pub mono_font_family: SharedString,
    pub canvas_bg: Hsla,
    pub title_text: Hsla,
    pub node_bg: Hsla,
    pub node_border: Hsla,
    pub node_text: Hsla,
    pub decision_bg: Hsla,
    pub decision_border: Hsla,
    pub cylinder_bg: Hsla,
    pub cylinder_border: Hsla,
    pub subgraph_bg: Hsla,
    pub subgraph_border: Hsla,
    pub subgraph_title: Hsla,
    pub header_accent_bg: Hsla,
    pub edge_stroke: Hsla,
    pub edge_label_bg: Hsla,
    pub edge_label_border: Hsla,
    pub edge_label_text: Hsla,
    pub note_bg: Hsla,
    pub note_border: Hsla,
    pub note_text: Hsla,
    pub seq_lifeline: Hsla,
    pub seq_activation_bg: Hsla,
    pub seq_activation_border: Hsla,
    pub seq_block_bg: Hsla,
    pub seq_block_border: Hsla,
    pub seq_block_badge_bg: Hsla,
    pub seq_block_badge_text: Hsla,
    pub start_end_fill: Hsla,
    pub grid_line: Hsla,
    pub palette: [Hsla; 8],
}

impl MermaidTheme {
    pub fn light() -> Self {
        Self {
            is_dark: false,
            font_family: SharedString::from("Microsoft YaHei UI"),
            mono_font_family: SharedString::from("Cascadia Mono"),
            canvas_bg: rgb(0xFFFFFF).into(),
            title_text: rgb(0x141821).into(),
            node_bg: rgb(0xF5F4FF).into(),
            node_border: rgb(0x7C71E8).into(),
            node_text: rgb(0x1E2430).into(),
            decision_bg: rgb(0xFFF9EC).into(),
            decision_border: rgb(0xD99124).into(),
            cylinder_bg: rgb(0xEFFBF8).into(),
            cylinder_border: rgb(0x0F9488).into(),
            subgraph_bg: rgb(0xF4F6FA).into(),
            subgraph_border: rgb(0xCBD4E1).into(),
            subgraph_title: rgb(0x475569).into(),
            header_accent_bg: rgb(0xECEAFF).into(),
            edge_stroke: rgb(0x64748B).into(),
            edge_label_bg: rgb(0xFFFFFF).into(),
            edge_label_border: rgb(0xE2E8F0).into(),
            edge_label_text: rgb(0x334155).into(),
            note_bg: rgb(0xFFFBEB).into(),
            note_border: rgb(0xE5B85B).into(),
            note_text: rgb(0x784A12).into(),
            seq_lifeline: rgb(0xB8C3D4).into(),
            seq_activation_bg: rgb(0xE5E2FF).into(),
            seq_activation_border: rgb(0x7C71E8).into(),
            seq_block_bg: rgba(0x6D5CE70A).into(),
            seq_block_border: rgb(0xA6B0C3).into(),
            seq_block_badge_bg: rgb(0xEAE7FE).into(),
            seq_block_badge_text: rgb(0x5243C7).into(),
            start_end_fill: rgb(0x334155).into(),
            grid_line: rgb(0xE6EAF2).into(),
            palette: [
                rgb(0x6D5CE7).into(),
                rgb(0x0D9488).into(),
                rgb(0x0284C7).into(),
                rgb(0xD97706).into(),
                rgb(0xE11D48).into(),
                rgb(0x059669).into(),
                rgb(0x9333EA).into(),
                rgb(0x475569).into(),
            ],
        }
    }

    pub fn dark() -> Self {
        Self {
            is_dark: true,
            font_family: SharedString::from("Microsoft YaHei UI"),
            mono_font_family: SharedString::from("Cascadia Mono"),
            canvas_bg: rgb(0x1B1F26).into(),
            title_text: rgb(0xF3F6FB).into(),
            node_bg: rgb(0x222736).into(),
            node_border: rgb(0x847AF0).into(),
            node_text: rgb(0xE8EDF5).into(),
            decision_bg: rgb(0x2B251B).into(),
            decision_border: rgb(0xDDA03B).into(),
            cylinder_bg: rgb(0x192B2B).into(),
            cylinder_border: rgb(0x2EB8A8).into(),
            subgraph_bg: rgb(0x1B202B).into(),
            subgraph_border: rgb(0x374154).into(),
            subgraph_title: rgb(0x9EAAC0).into(),
            header_accent_bg: rgb(0x2A2B45).into(),
            edge_stroke: rgb(0x8896AE).into(),
            edge_label_bg: rgb(0x1E232E).into(),
            edge_label_border: rgb(0x323B4D).into(),
            edge_label_text: rgb(0xCBD5E1).into(),
            note_bg: rgb(0x2D2618).into(),
            note_border: rgb(0x8A6A2C).into(),
            note_text: rgb(0xF4CF82).into(),
            seq_lifeline: rgb(0x444F64).into(),
            seq_activation_bg: rgb(0x34325B).into(),
            seq_activation_border: rgb(0x948BF5).into(),
            seq_block_bg: rgba(0x8B80F912).into(),
            seq_block_border: rgb(0x4A556A).into(),
            seq_block_badge_bg: rgb(0x2D2B4C).into(),
            seq_block_badge_text: rgb(0xC7BFFF).into(),
            start_end_fill: rgb(0xCBD5E1).into(),
            grid_line: rgb(0x262D3B).into(),
            palette: [
                rgb(0x6C5CE7).into(),
                rgb(0x0F766E).into(),
                rgb(0x0369A1).into(),
                rgb(0xB45309).into(),
                rgb(0xBE123C).into(),
                rgb(0x047857).into(),
                rgb(0x7E22CE).into(),
                rgb(0x475569).into(),
            ],
        }
    }
}

/// Complete configurable theme for [`crate::MarkdownView`], [`crate::MathView`],
/// and [`crate::CodeBlockView`].
#[derive(Debug, Clone)]
pub struct MarkdownTheme {
    pub is_dark: bool,

    // Typography & layout measure
    pub body_font_family: SharedString,
    pub mono_font_family: SharedString,
    pub base_font_size: f32,
    pub line_height_ratio: f32,
    pub max_reading_width: f32,
    pub show_code_line_numbers: bool,

    // Core surfaces & ink
    pub bg: Hsla,
    pub surface_subtle: Hsla,
    pub text_primary: Hsla,
    pub text_heading: Hsla,
    pub text_secondary: Hsla,
    pub text_muted: Hsla,
    pub border: Hsla,
    pub border_subtle: Hsla,

    // Links & wikilinks
    pub link: Hsla,
    pub link_hover: Hsla,
    pub link_underline: Hsla,
    pub wikilink_hover_bg: Hsla,

    // Inline code & highlight
    pub inline_code_bg: Hsla,
    pub inline_code_border: Hsla,
    pub inline_code_text: Hsla,
    pub mark_highlight_bg: Hsla,

    // Frontmatter properties & tag pills
    pub property_label: Hsla,
    pub property_icon: Hsla,
    pub alias_chip_bg: Hsla,
    pub alias_chip_hover: Hsla,
    pub alias_chip_text: Hsla,
    pub tag_bg: Hsla,
    pub tag_hover_bg: Hsla,
    pub tag_border: Hsla,
    pub tag_text: Hsla,

    // Blockquote
    pub blockquote_bg: Hsla,
    pub blockquote_bar: Hsla,
    pub blockquote_text: Hsla,

    // Code block card
    pub code_bg: Hsla,
    pub code_header_bg: Hsla,
    pub code_border: Hsla,
    pub code_gutter: Hsla,
    pub code_lang_badge_bg: Hsla,
    pub code_lang_badge_text: Hsla,
    pub code_copy_hover_bg: Hsla,
    pub code_copied_text: Hsla,

    // Table
    pub table_header_bg: Hsla,
    pub table_row_alt_bg: Hsla,
    pub table_border: Hsla,

    // Task checkbox
    pub checkbox_checked_bg: Hsla,
    pub checkbox_checked_fg: Hsla,
    pub checkbox_border: Hsla,

    // Status / notices
    pub warn_bg: Hsla,
    pub warn_border: Hsla,
    pub warn_text: Hsla,

    // Sub-themes
    pub syntax: SyntaxTheme,
    pub math: MathTheme,
    pub mermaid: MermaidTheme,
}

impl MarkdownTheme {
    /// Refined Paper-White scholarly light theme (inspired by the reference design).
    pub fn light() -> Self {
        Self {
            is_dark: false,
            body_font_family: SharedString::from("Microsoft YaHei UI"),
            mono_font_family: SharedString::from("Cascadia Mono"),
            base_font_size: 15.5,
            line_height_ratio: 1.72,
            max_reading_width: 780.0,
            show_code_line_numbers: true,

            bg: rgb(0xFFFFFF).into(),
            surface_subtle: rgb(0xF8F9FB).into(),
            text_primary: rgb(0x222732).into(),
            text_heading: rgb(0x141821).into(),
            text_secondary: rgb(0x5F6B7C).into(),
            text_muted: rgb(0x8D97A6).into(),
            border: rgb(0xE5E8EE).into(),
            border_subtle: rgb(0xEFF1F5).into(),

            link: rgb(0x3F3F46).into(),
            link_hover: rgb(0x18181B).into(),
            link_underline: rgba(0x3F3F4673).into(),
            wikilink_hover_bg: rgba(0x18181B0D).into(),

            inline_code_bg: rgba(0x0F172A0E).into(),
            inline_code_border: rgba(0x0F172A18).into(),
            inline_code_text: rgb(0x1E2430).into(),
            mark_highlight_bg: rgba(0xFEF08AB8).into(),

            property_label: rgb(0x6B7280).into(),
            property_icon: rgb(0x7A8494).into(),
            alias_chip_bg: rgba(0x00000000).into(),
            alias_chip_hover: rgb(0xF3F4F6).into(),
            alias_chip_text: rgb(0x2E3543).into(),
            tag_bg: rgb(0xF2F2F4).into(),
            tag_hover_bg: rgb(0xE7E7EA).into(),
            tag_border: rgba(0x18181B1A).into(),
            tag_text: rgb(0x52525B).into(),

            blockquote_bg: rgb(0xF8FAFC).into(),
            blockquote_bar: rgb(0xA1A1AA).into(),
            blockquote_text: rgb(0x475569).into(),

            code_bg: rgb(0xF8F9FB).into(),
            code_header_bg: rgb(0xF1F3F7).into(),
            code_border: rgb(0xE4E7EE).into(),
            code_gutter: rgb(0x9CA6B5).into(),
            code_lang_badge_bg: rgb(0xE7EBF2).into(),
            code_lang_badge_text: rgb(0x475569).into(),
            code_copy_hover_bg: rgb(0xE5E8F0).into(),
            code_copied_text: rgb(0x0F766E).into(),

            table_header_bg: rgb(0xF6F7FA).into(),
            table_row_alt_bg: rgb(0xFBFCFE).into(),
            table_border: rgb(0xE5E8EE).into(),

            checkbox_checked_bg: rgb(0x3F3F46).into(),
            checkbox_checked_fg: rgb(0xFFFFFF).into(),
            checkbox_border: rgb(0xCBD2DC).into(),

            warn_bg: rgb(0xFFFBEB).into(),
            warn_border: rgb(0xFDE68A).into(),
            warn_text: rgb(0xB45309).into(),

            syntax: SyntaxTheme::light(),
            math: MathTheme {
                math_font_family: SharedString::from("Cambria Math"),
                text_font_family: SharedString::from("Microsoft YaHei UI"),
                mono_font_family: SharedString::from("Cascadia Mono"),
                color: rgb(0x181C24).into(),
                error_color: rgb(0xC2410C).into(),
                box_border: rgb(0x2B313D).into(),
                display_font_size: 17.5,
                inline_scale: 1.04,
            },
            mermaid: MermaidTheme::light(),
        }
    }

    /// Deep Charcoal & Luminous Indigo dark theme, matching Weftleaf's dark surface.
    pub fn dark() -> Self {
        Self {
            is_dark: true,
            body_font_family: SharedString::from("Microsoft YaHei UI"),
            mono_font_family: SharedString::from("Cascadia Mono"),
            base_font_size: 15.5,
            line_height_ratio: 1.72,
            max_reading_width: 780.0,
            show_code_line_numbers: true,

            bg: rgb(0x1B1F26).into(),
            surface_subtle: rgb(0x20252E).into(),
            text_primary: rgb(0xE2E7F0).into(),
            text_heading: rgb(0xF3F6FB).into(),
            text_secondary: rgb(0x9BA6B8).into(),
            text_muted: rgb(0x6B768A).into(),
            border: rgb(0x2C3340).into(),
            border_subtle: rgb(0x252B36).into(),

            link: rgb(0xD4D4D8).into(),
            link_hover: rgb(0xFAFAFA).into(),
            link_underline: rgba(0xD4D4D873).into(),
            wikilink_hover_bg: rgba(0xFFFFFF14).into(),

            inline_code_bg: rgba(0xFFFFFF14).into(),
            inline_code_border: rgba(0xFFFFFF1C).into(),
            inline_code_text: rgb(0xE8EDF5).into(),
            mark_highlight_bg: rgba(0xFACC1542).into(),

            property_label: rgb(0x8E9AAB).into(),
            property_icon: rgb(0x7E8A9E).into(),
            alias_chip_bg: rgba(0x00000000).into(),
            alias_chip_hover: rgb(0x262C37).into(),
            alias_chip_text: rgb(0xD3DAE6).into(),
            tag_bg: rgba(0xFFFFFF14).into(),
            tag_hover_bg: rgba(0xFFFFFF22).into(),
            tag_border: rgba(0xFFFFFF26).into(),
            tag_text: rgb(0xD4D4D8).into(),

            blockquote_bg: rgb(0x1F242D).into(),
            blockquote_bar: rgb(0x71717A).into(),
            blockquote_text: rgb(0xA8B3C6).into(),

            code_bg: rgb(0x151920).into(),
            code_header_bg: rgb(0x1C212B).into(),
            code_border: rgb(0x29303D).into(),
            code_gutter: rgb(0x556075).into(),
            code_lang_badge_bg: rgb(0x262D3B).into(),
            code_lang_badge_text: rgb(0xA5B1C4).into(),
            code_copy_hover_bg: rgb(0x2A3242).into(),
            code_copied_text: rgb(0x34D399).into(),

            table_header_bg: rgb(0x202630).into(),
            table_row_alt_bg: rgb(0x1E232B).into(),
            table_border: rgb(0x2C3340).into(),

            checkbox_checked_bg: rgb(0xD4D4D8).into(),
            checkbox_checked_fg: rgb(0x1C1C1F).into(),
            checkbox_border: rgb(0x454E61).into(),

            warn_bg: rgb(0x2E2414).into(),
            warn_border: rgb(0x5A431E).into(),
            warn_text: rgb(0xF5B959).into(),

            syntax: SyntaxTheme::dark(),
            math: MathTheme {
                math_font_family: SharedString::from("Cambria Math"),
                text_font_family: SharedString::from("Microsoft YaHei UI"),
                mono_font_family: SharedString::from("Cascadia Mono"),
                color: rgb(0xECF0F7).into(),
                error_color: rgb(0xFB923C).into(),
                box_border: rgb(0xA8B3C6).into(),
                display_font_size: 17.5,
                inline_scale: 1.04,
            },
            mermaid: MermaidTheme::dark(),
        }
    }

    /// Convenience selector matching host dark/light mode.
    pub fn for_dark(is_dark: bool) -> Self {
        if is_dark { Self::dark() } else { Self::light() }
    }

    pub fn with_bg(mut self, bg: Hsla) -> Self {
        self.bg = bg;
        self.mermaid.canvas_bg = bg;
        self
    }

    pub fn with_max_reading_width(mut self, width: f32) -> Self {
        self.max_reading_width = width;
        self
    }

    pub fn with_base_font_size(mut self, size: f32) -> Self {
        self.base_font_size = size;
        self.math.display_font_size = size * 1.13;
        self
    }

    pub fn with_body_font_family(mut self, family: impl Into<SharedString>) -> Self {
        let family = family.into();
        self.body_font_family = family.clone();
        self.math.text_font_family = family.clone();
        self.mermaid.font_family = family;
        self
    }

    pub fn with_mono_font_family(mut self, family: impl Into<SharedString>) -> Self {
        let family = family.into();
        self.mono_font_family = family.clone();
        self.math.mono_font_family = family.clone();
        self.mermaid.mono_font_family = family;
        self
    }

    pub fn with_code_line_numbers(mut self, show: bool) -> Self {
        self.show_code_line_numbers = show;
        self
    }

    /// Heading `(font_px, margin_top, margin_bottom, weight, color)` shared by the preview and the
    /// in-place source editor so clicking a heading to edit it never shifts the layout.
    pub fn heading_metrics(&self, level: u8, compact: bool) -> (f32, f32, f32, FontWeight, Hsla) {
        let h1_scale = if compact { 1.46 } else { 1.56 };
        let (scale, mt, mb, weight) = match level {
            1 => (h1_scale, 18.0, 8.0, FontWeight::BOLD),
            2 => (1.28, 18.0, 6.0, FontWeight::BOLD),
            3 => (1.12, 14.0, 5.0, FontWeight::SEMIBOLD),
            4 => (1.03, 12.0, 4.0, FontWeight::SEMIBOLD),
            5 => (0.96, 10.0, 4.0, FontWeight::SEMIBOLD),
            _ => (0.90, 8.0, 4.0, FontWeight::MEDIUM),
        };
        let color = if level <= 4 {
            self.text_heading
        } else {
            self.text_secondary
        };
        (self.base_font_size * scale, mt, mb, weight, color)
    }

    /// Resolves palette tokens for any [`CalloutKind`] in light or dark mode.
    pub fn callout_colors(&self, kind: CalloutKind) -> CalloutColors {
        if self.is_dark {
            match kind {
                CalloutKind::Abstract => CalloutColors {
                    bg: rgb(0x122A2B).into(),
                    border: rgba(0x2DD4BF36).into(),
                    title: rgb(0x2DD4BF).into(),
                    icon: rgb(0x2DD4BF).into(),
                },
                CalloutKind::Tip => CalloutColors {
                    bg: rgb(0x112932).into(),
                    border: rgba(0x22D3EE36).into(),
                    title: rgb(0x22D3EE).into(),
                    icon: rgb(0x22D3EE).into(),
                },
                CalloutKind::Note => CalloutColors {
                    bg: rgb(0x152338).into(),
                    border: rgba(0x60A5FA38).into(),
                    title: rgb(0x60A5FA).into(),
                    icon: rgb(0x60A5FA).into(),
                },
                CalloutKind::Success => CalloutColors {
                    bg: rgb(0x112921).into(),
                    border: rgba(0x34D39938).into(),
                    title: rgb(0x34D399).into(),
                    icon: rgb(0x34D399).into(),
                },
                CalloutKind::Question => CalloutColors {
                    bg: rgb(0x2C2212).into(),
                    border: rgba(0xFBBF243A).into(),
                    title: rgb(0xFBBF24).into(),
                    icon: rgb(0xFBBF24).into(),
                },
                CalloutKind::Warning => CalloutColors {
                    bg: rgb(0x2E1D13).into(),
                    border: rgba(0xFB923C3A).into(),
                    title: rgb(0xFB923C).into(),
                    icon: rgb(0xFB923C).into(),
                },
                CalloutKind::Danger => CalloutColors {
                    bg: rgb(0x30161D).into(),
                    border: rgba(0xFB71853A).into(),
                    title: rgb(0xFB7185).into(),
                    icon: rgb(0xFB7185).into(),
                },
                CalloutKind::Example => CalloutColors {
                    bg: rgb(0x201936).into(),
                    border: rgba(0xA78BFA38).into(),
                    title: rgb(0xA78BFA).into(),
                    icon: rgb(0xA78BFA).into(),
                },
                CalloutKind::Quote => CalloutColors {
                    bg: rgb(0x1F2530).into(),
                    border: rgba(0x94A3B834).into(),
                    title: rgb(0x94A3B8).into(),
                    icon: rgb(0x94A3B8).into(),
                },
            }
        } else {
            match kind {
                // Soft mint-teal card matching the reference screenshot's "题目" callout
                CalloutKind::Abstract => CalloutColors {
                    bg: rgb(0xE8F8F6).into(),
                    border: rgba(0x0D94881F).into(),
                    title: rgb(0x0C9488).into(),
                    icon: rgb(0x0C9488).into(),
                },
                // Crisp aqua-teal card matching the reference screenshot's "核心操作" callout
                CalloutKind::Tip => CalloutColors {
                    bg: rgb(0xE7F7FA).into(),
                    border: rgba(0x0891B21F).into(),
                    title: rgb(0x0891B2).into(),
                    icon: rgb(0x0891B2).into(),
                },
                CalloutKind::Note => CalloutColors {
                    bg: rgb(0xEEF5FF).into(),
                    border: rgba(0x2563EB1F).into(),
                    title: rgb(0x2563EB).into(),
                    icon: rgb(0x2563EB).into(),
                },
                CalloutKind::Success => CalloutColors {
                    bg: rgb(0xECFDF5).into(),
                    border: rgba(0x0596691F).into(),
                    title: rgb(0x059669).into(),
                    icon: rgb(0x059669).into(),
                },
                CalloutKind::Question => CalloutColors {
                    bg: rgb(0xFFFBEB).into(),
                    border: rgba(0xD9770624).into(),
                    title: rgb(0xC27803).into(),
                    icon: rgb(0xC27803).into(),
                },
                CalloutKind::Warning => CalloutColors {
                    bg: rgb(0xFFF7ED).into(),
                    border: rgba(0xEA580C24).into(),
                    title: rgb(0xD9580A).into(),
                    icon: rgb(0xD9580A).into(),
                },
                CalloutKind::Danger => CalloutColors {
                    bg: rgb(0xFFF1F2).into(),
                    border: rgba(0xE11D4822).into(),
                    title: rgb(0xDC264A).into(),
                    icon: rgb(0xDC264A).into(),
                },
                CalloutKind::Example => CalloutColors {
                    bg: rgb(0xF5F3FF).into(),
                    border: rgba(0x7C3AED20).into(),
                    title: rgb(0x6D28D9).into(),
                    icon: rgb(0x6D28D9).into(),
                },
                CalloutKind::Quote => CalloutColors {
                    bg: rgb(0xF6F8FA).into(),
                    border: rgba(0x64748B24).into(),
                    title: rgb(0x475569).into(),
                    icon: rgb(0x475569).into(),
                },
            }
        }
    }
}
