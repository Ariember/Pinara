//! # `pinara-markdown`
//!
//! Standalone, zero-WebView, native GPUI rendering kit for:
//! - **Markdown** (Obsidian & GFM: YAML properties, callouts, tables, task lists, footnotes,
//!   `[[wikilinks]]`, `#tags`, `==highlights==`, CJK-aware baseline-aligned inline flow)
//! - **LaTeX Mathematics** (pure-Rust recursive-descent parser + TeX box-and-glue layout + GPU
//!   painter for inline `$...$` and display `$$...$$`: fractions, roots, scripts, limits,
//!   `\boxed{...}`, stretchy delimiters, matrices, cases, aligned equations, CJK text in math)
//! - **Code Syntax Highlighting** (pure-Rust state-machine lexer for 20+ languages + bespoke
//!   light/dark palettes + copyable [`CodeBlockView`] cards)
//!
//! ## Standalone Migration
//!
//! This crate depends ONLY on `gpui-kit` and `pulldown-cmark`, embeds all SVG icons internally,
//! and has zero dependency on any Weftleaf daemon/storage/core crate. To reuse in another GPUI
//! application, copy `crates/pinara-markdown`, depend on it, and render:
//!
//! ```ignore
//! use pinara_markdown::{MarkdownDocument, MarkdownTheme, MarkdownView};
//!
//! let doc = MarkdownDocument::parse(markdown_source);
//! let theme = MarkdownTheme::light();
//! MarkdownView::new("my-markdown", &doc, &theme)
//!     .document_title("示例笔记")
//! ```

mod cjk_emphasis;
pub mod code_block;
pub mod hscroll;
mod html;
pub mod icons;
pub mod inline_flow;
pub mod latex;
pub mod live_math;
pub mod mermaid;
pub mod parser;
pub mod render;
pub mod scroll;
pub mod selection;
pub mod syntax;
mod table;
pub(crate) mod text_shaper;
pub mod theme;

pub use code_block::CodeBlockView;
pub use hscroll::{HScrollBarColors, HorizontalScrollBox};
pub use icons::MdIcon;
pub use inline_flow::{FlowAlign, InlineAction, InlineFlowElement};
pub use latex::{MathBox, MathNode, MathStyle, MathView, parse_latex};
pub use live_math::{
    LiveMathPreview, display_math_initial_cursor_offset, extract_live_math_preview,
    find_inline_math_cursor_offset,
};
pub use mermaid::{
    MermaidBlockView, MermaidCanvas, MermaidDiagram, MermaidDiagramKind, MermaidDiagramView,
    MermaidDisplayMode, MermaidParseError, layout_mermaid, paint_mermaid_canvas, parse_mermaid,
};
pub use parser::{
    Block, FootnoteDef, Frontmatter, FrontmatterProperty, FrontmatterValue, Inline, LineRange,
    ListItem, MarkdownDocument, OutlineHeading, SourceSpan, TableAlign,
};
pub use render::{BlockActivation, ImageRenderRequest, MarkdownView};
pub use scroll::MarkdownScrollController;
pub use selection::MarkdownSelectionController;
pub use syntax::{HighlightedLine, Language, TokenKind, highlight_code};
pub use theme::{CalloutColors, CalloutKind, MarkdownTheme, MathTheme, MermaidTheme, SyntaxTheme};
