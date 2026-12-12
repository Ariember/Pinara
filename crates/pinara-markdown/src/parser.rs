//! Pure-Rust Markdown document parser for `pinara-markdown`.
//!
//! Built on `pulldown-cmark` (`into_offset_iter`) with full support for:
//! - YAML frontmatter (preserving key order, inline & block lists, aliases, tags)
//! - Obsidian & GitHub Callouts (`> [!abstract] 题目`, `> [!tip]+`, `> [!warning]-`, ...)
//! - Inline LaTeX (`$...$`) and Display LaTeX (`$$...$$`, ```` ```math ```` / `latex` / `katex`)
//! - GFM tables with column alignment, task lists, nested lists, footnotes
//! - `[[wikilink]]`, `![[embed]]`, `#tag`, `==highlight==`, `^sup^`, `~sub~`, `~~strike~~`
//! - Raw HTML: passive native text formatting with literal fallback for other markup.

use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use crate::theme::CalloutKind;

/// 1-based line span in the original Markdown source (for click-to-jump integrations).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LineRange {
    pub start_line: u32,
    pub end_line: u32,
}

/// Half-open UTF-8 byte span (`start..end`) in the original Markdown source passed to
/// [`MarkdownDocument::parse`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct SourceSpan {
    pub start: usize,
    pub end: usize,
}

impl SourceSpan {
    pub fn new(start: usize, end: usize) -> Self {
        Self {
            start,
            end: end.max(start),
        }
    }

    pub fn is_empty(self) -> bool {
        self.start >= self.end
    }

    pub fn range(self) -> std::ops::Range<usize> {
        self.start..self.end
    }

    /// Returns `true` if `self` and `other` share at least one byte (or are both empty at the
    /// exact same offset).
    pub fn overlaps(self, other: Self) -> bool {
        if self.is_empty() && other.is_empty() {
            self.start == other.start
        } else if self.is_empty() {
            self.start >= other.start && self.start < other.end
        } else if other.is_empty() {
            other.start >= self.start && other.start < self.end
        } else {
            self.start < other.end && other.start < self.end
        }
    }

    /// Safely slices `source` if both bounds lie within `source` on UTF-8 character boundaries.
    pub fn slice(self, source: &str) -> Option<&str> {
        if self.start <= self.end
            && self.end <= source.len()
            && source.is_char_boundary(self.start)
            && source.is_char_boundary(self.end)
        {
            Some(&source[self.start..self.end])
        } else {
            None
        }
    }
}

/// Column text alignment for Markdown tables.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TableAlign {
    #[default]
    Left,
    Center,
    Right,
}

impl From<Alignment> for TableAlign {
    fn from(value: Alignment) -> Self {
        match value {
            Alignment::Center => Self::Center,
            Alignment::Right => Self::Right,
            Alignment::None | Alignment::Left => Self::Left,
        }
    }
}

/// Typed value of a YAML frontmatter property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrontmatterValue {
    Scalar(String),
    List(Vec<String>),
    Nested(String),
}

/// Single ordered property entry parsed from YAML frontmatter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontmatterProperty {
    pub key: String,
    pub value: FrontmatterValue,
}

/// Parsed YAML frontmatter metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frontmatter {
    pub title: Option<String>,
    pub aliases: Vec<String>,
    pub tags: Vec<String>,
    pub properties: Vec<FrontmatterProperty>,
    pub range: LineRange,
    pub span: SourceSpan,
}

/// Inline content nodes inside paragraphs, headings, callout titles, and table cells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inline {
    Text(String),
    Strong(Vec<Inline>),
    Emphasis(Vec<Inline>),
    Strikethrough(Vec<Inline>),
    Highlight(Vec<Inline>),
    Superscript(Vec<Inline>),
    Subscript(Vec<Inline>),
    InlineCode(String),
    Math(String),
    Link {
        url: String,
        title: String,
        inlines: Vec<Inline>,
        is_external: bool,
    },
    Image {
        url: String,
        alt: String,
        is_remote: bool,
    },
    WikiLink {
        raw_target: String,
        target_path: String,
        target_heading: Option<String>,
        display: String,
    },
    WikiEmbed {
        raw_target: String,
        target_path: String,
        alt: Option<String>,
    },
    Tag(String),
    FootnoteRef(String),
    SoftBreak,
    HardBreak,
    RawHtml(String),
}

/// List item inside an ordered, unordered, or task list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListItem {
    pub task_checked: Option<bool>,
    /// Exact UTF-8 byte span of the `[ ]` / `[x]` task marker in the original Markdown source.
    pub task_marker_span: Option<SourceSpan>,
    pub blocks: Vec<Block>,
    pub range: LineRange,
}

/// Footnote definition collected for bottom-of-document rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FootnoteDef {
    pub label: String,
    pub blocks: Vec<Block>,
    pub range: LineRange,
    pub span: SourceSpan,
}

/// Block-level AST nodes of a parsed Markdown document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Heading {
        level: u8,
        plain_text: String,
        inlines: Vec<Inline>,
        range: LineRange,
        span: SourceSpan,
    },
    Paragraph {
        inlines: Vec<Inline>,
        range: LineRange,
        span: SourceSpan,
    },
    DisplayMath {
        latex: String,
        range: LineRange,
        span: SourceSpan,
    },
    Mermaid {
        code: String,
        range: LineRange,
        span: SourceSpan,
    },
    CodeBlock {
        language: Option<String>,
        code: String,
        /// `true` for CommonMark 4-space / tab indented code blocks (`CodeBlockKind::Indented`),
        /// `false` for explicit fenced code blocks (`` ``` `` / `~~~`).
        indented: bool,
        notice: Option<String>,
        range: LineRange,
        span: SourceSpan,
    },
    Callout {
        kind: CalloutKind,
        raw_type: String,
        title: Vec<Inline>,
        foldable: Option<bool>,
        blocks: Vec<Block>,
        range: LineRange,
        span: SourceSpan,
    },
    BlockQuote {
        blocks: Vec<Block>,
        range: LineRange,
        span: SourceSpan,
    },
    List {
        ordered_start: Option<u64>,
        items: Vec<ListItem>,
        range: LineRange,
        span: SourceSpan,
    },
    Table {
        alignments: Vec<TableAlign>,
        headers: Vec<Vec<Inline>>,
        header_spans: Vec<SourceSpan>,
        rows: Vec<Vec<Vec<Inline>>>,
        row_spans: Vec<Vec<SourceSpan>>,
        range: LineRange,
        span: SourceSpan,
    },
    ThematicBreak {
        range: LineRange,
        span: SourceSpan,
    },
    RawHtml {
        raw: String,
        range: LineRange,
        span: SourceSpan,
    },
}

impl Block {
    pub fn range(&self) -> LineRange {
        match self {
            Self::Heading { range, .. }
            | Self::Paragraph { range, .. }
            | Self::DisplayMath { range, .. }
            | Self::Mermaid { range, .. }
            | Self::CodeBlock { range, .. }
            | Self::Callout { range, .. }
            | Self::BlockQuote { range, .. }
            | Self::List { range, .. }
            | Self::Table { range, .. }
            | Self::ThematicBreak { range, .. }
            | Self::RawHtml { range, .. } => *range,
        }
    }

    pub fn span(&self) -> SourceSpan {
        match self {
            Self::Heading { span, .. }
            | Self::Paragraph { span, .. }
            | Self::DisplayMath { span, .. }
            | Self::Mermaid { span, .. }
            | Self::CodeBlock { span, .. }
            | Self::Callout { span, .. }
            | Self::BlockQuote { span, .. }
            | Self::List { span, .. }
            | Self::Table { span, .. }
            | Self::ThematicBreak { span, .. }
            | Self::RawHtml { span, .. } => *span,
        }
    }

    pub fn is_display_math(&self) -> bool {
        matches!(self, Self::DisplayMath { .. })
    }
}

/// Extracted heading item for table-of-contents / outline panels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineHeading {
    pub level: u8,
    pub text: String,
    pub range: LineRange,
}

/// Complete parsed Markdown document ready for [`crate::MarkdownView`] rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownDocument {
    pub frontmatter: Option<Frontmatter>,
    pub headings: Vec<OutlineHeading>,
    pub blocks: Vec<Block>,
    pub footnotes: Vec<FootnoteDef>,
}

impl MarkdownDocument {
    /// Parses a UTF-8 Markdown document (tolerating an optional leading UTF-8 BOM).
    pub fn parse(input: &str) -> Self {
        let bom_len = if input.starts_with('\u{FEFF}') { 3 } else { 0 };
        let text = &input[bom_len..];
        let line_index = LineIndex::new(text);
        let (frontmatter, body_start) = extract_frontmatter(input, bom_len, text, &line_index);
        let body = &text[body_start..];

        let mut opts = Options::empty();
        opts.insert(Options::ENABLE_TABLES);
        opts.insert(Options::ENABLE_TASKLISTS);
        opts.insert(Options::ENABLE_STRIKETHROUGH);
        opts.insert(Options::ENABLE_FOOTNOTES);
        opts.insert(Options::ENABLE_MATH);
        opts.insert(Options::ENABLE_SUPERSCRIPT);
        opts.insert(Options::ENABLE_SUBSCRIPT);

        let prepared = crate::cjk_emphasis::CjkEmphasisPrepared::prepare(body);
        let mut builder = DocBuilder::new(input, bom_len, &line_index);
        for (event, rel_range) in Parser::new_ext(prepared.as_str(), opts).into_offset_iter() {
            let Some(event) = prepared.strip_event(event) else {
                continue;
            };
            let abs_start = body_start + prepared.map_offset(rel_range.start);
            let abs_end = body_start + prepared.map_offset(rel_range.end);
            builder.handle_event(event, abs_start, abs_end);
        }

        let (blocks, footnotes) = builder.finish();
        let mut headings = Vec::new();
        collect_outline_headings(&blocks, &mut headings);
        Self {
            frontmatter,
            headings,
            blocks,
            footnotes,
        }
    }

    /// Collects all non-remote local image and embed paths referenced anywhere in the document.
    pub fn collect_local_image_targets(&self) -> Vec<String> {
        self.collect_image_targets(false)
    }

    /// Collects all distinct remote (`http(s)://`, `ftp://`, ...) image URLs referenced anywhere in
    /// the document. Embeds (`![[...]]`) are always vault-local and never included.
    pub fn collect_remote_image_targets(&self) -> Vec<String> {
        self.collect_image_targets(true)
    }

    fn collect_image_targets(&self, remote: bool) -> Vec<String> {
        let mut out = Vec::new();
        collect_block_images(&self.blocks, remote, &mut out);
        for f in &self.footnotes {
            collect_block_images(&f.blocks, remote, &mut out);
        }
        out
    }

    /// Returns `true` if this document contains at least one fenced `mermaid` diagram block.
    pub fn has_mermaid(&self) -> bool {
        blocks_contain_mermaid(&self.blocks)
            || self
                .footnotes
                .iter()
                .any(|f| blocks_contain_mermaid(&f.blocks))
    }
}

fn blocks_contain_mermaid(blocks: &[Block]) -> bool {
    blocks.iter().any(|block| match block {
        Block::Mermaid { .. } => true,
        Block::Callout { blocks, .. } | Block::BlockQuote { blocks, .. } => {
            blocks_contain_mermaid(blocks)
        }
        Block::List { items, .. } => items.iter().any(|i| blocks_contain_mermaid(&i.blocks)),
        _ => false,
    })
}

fn collect_outline_headings(blocks: &[Block], out: &mut Vec<OutlineHeading>) {
    for block in blocks {
        match block {
            Block::Heading {
                level,
                plain_text,
                range,
                ..
            } => out.push(OutlineHeading {
                level: *level,
                text: plain_text.clone(),
                range: *range,
            }),
            Block::Callout { blocks, .. } | Block::BlockQuote { blocks, .. } => {
                collect_outline_headings(blocks, out);
            }
            Block::List { items, .. } => {
                for item in items {
                    collect_outline_headings(&item.blocks, out);
                }
            }
            _ => {}
        }
    }
}

fn collect_block_images(blocks: &[Block], remote: bool, out: &mut Vec<String>) {
    for block in blocks {
        match block {
            Block::Heading { inlines, .. } | Block::Paragraph { inlines, .. } => {
                collect_inline_images(inlines, remote, out);
            }
            Block::Callout { title, blocks, .. } => {
                collect_inline_images(title, remote, out);
                collect_block_images(blocks, remote, out);
            }
            Block::BlockQuote { blocks, .. } => collect_block_images(blocks, remote, out),
            Block::List { items, .. } => {
                for item in items {
                    collect_block_images(&item.blocks, remote, out);
                }
            }
            Block::Table { headers, rows, .. } => {
                for cell in headers {
                    collect_inline_images(cell, remote, out);
                }
                for row in rows {
                    for cell in row {
                        collect_inline_images(cell, remote, out);
                    }
                }
            }
            _ => {}
        }
    }
}

fn collect_inline_images(inlines: &[Inline], remote: bool, out: &mut Vec<String>) {
    for inline in inlines {
        match inline {
            Inline::Image { url, is_remote, .. } => {
                if *is_remote == remote && !out.contains(url) {
                    out.push(url.clone());
                }
            }
            Inline::WikiEmbed { target_path, .. } => {
                if !remote && !out.contains(target_path) {
                    out.push(target_path.clone());
                }
            }
            Inline::Strong(c)
            | Inline::Emphasis(c)
            | Inline::Strikethrough(c)
            | Inline::Highlight(c)
            | Inline::Superscript(c)
            | Inline::Subscript(c)
            | Inline::Link { inlines: c, .. } => collect_inline_images(c, remote, out),
            _ => {}
        }
    }
}

/// Checks whether a URL uses an external scheme (`http://`, `https://`, `mailto:`, etc.).
pub fn is_external_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("ftp://")
        || lower.starts_with("tel:")
}

/// Parses `target#heading|alias` inside `[[...]]` or `![[...]]`.
pub fn parse_wikilink_inner(inner: &str) -> (String, Option<String>, Option<String>) {
    let (target_part, alias) = match inner.split_once('|') {
        Some((t, a)) => {
            let a = a.trim();
            (t.trim(), (!a.is_empty()).then(|| a.to_string()))
        }
        None => (inner.trim(), None),
    };

    let (path, heading) = match target_part.split_once('#') {
        Some((p, h)) => {
            let h = h.trim();
            (p.trim(), (!h.is_empty()).then(|| h.to_string()))
        }
        None => (target_part, None),
    };

    (path.to_string(), heading, alias)
}

struct LineIndex {
    line_starts: Vec<usize>,
}

impl LineIndex {
    fn new(text: &str) -> Self {
        let mut line_starts = vec![0usize];
        for (idx, b) in text.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(idx + 1);
            }
        }
        Self { line_starts }
    }

    fn line_of_byte(&self, byte_offset: usize) -> u32 {
        let idx = self
            .line_starts
            .partition_point(|&start| start <= byte_offset);
        idx.max(1) as u32
    }

    fn range(&self, start: usize, end: usize) -> LineRange {
        let clamped_end = if end > start {
            end.saturating_sub(1)
        } else {
            start
        };
        LineRange {
            start_line: self.line_of_byte(start),
            end_line: self.line_of_byte(clamped_end),
        }
    }
}

/// Trims leading and trailing line terminators (`\r\n` / `\n`) that `pulldown-cmark` attaches
/// around block boundaries, while keeping horizontal indentation and interior newlines intact.
fn normalize_block_span(input: &str, bom_len: usize, start: usize, end: usize) -> SourceSpan {
    let mut s = (bom_len + start).min(input.len());
    let mut e = (bom_len + end).min(input.len()).max(s);
    while s < input.len() && !input.is_char_boundary(s) {
        s += 1;
    }
    while e > s && !input.is_char_boundary(e) {
        e -= 1;
    }
    while s < e {
        if input[s..e].starts_with("\r\n") {
            s += 2;
        } else if input[s..e].starts_with('\n') {
            s += 1;
        } else {
            break;
        }
    }
    while s < e {
        if input[s..e].ends_with("\r\n") {
            e -= 2;
        } else if input[s..e].ends_with('\n') {
            e -= 1;
        } else {
            break;
        }
    }
    SourceSpan::new(s, e)
}

/// Extends an indented code block's span start back to the beginning of its first line when
/// `pulldown-cmark` starts the event offset after the leading 4-space / tab indentation, so
/// in-place editing exposes and preserves the real leading whitespace.
fn normalize_indented_code_span(
    input: &str,
    bom_len: usize,
    start: usize,
    end: usize,
) -> SourceSpan {
    let span = normalize_block_span(input, bom_len, start, end);
    let bytes = input.as_bytes();
    let mut line_start = span.start;
    while line_start > bom_len && bytes[line_start - 1] != b'\n' {
        line_start -= 1;
    }
    if line_start < span.start
        && bytes[line_start..span.start]
            .iter()
            .all(|&b| b == b' ' || b == b'\t')
    {
        SourceSpan::new(line_start, span.end)
    } else {
        span
    }
}

fn extract_frontmatter(
    input: &str,
    bom_len: usize,
    text: &str,
    line_index: &LineIndex,
) -> (Option<Frontmatter>, usize) {
    let first_line_end = if text.starts_with("---\r\n") {
        5
    } else if text.starts_with("---\n") {
        4
    } else {
        return (None, 0);
    };

    let mut pos = first_line_end;
    let mut closing_start = None;
    let mut closing_after = None;

    while pos <= text.len() {
        let rest = &text[pos..];
        let line_len = rest.find('\n').map(|i| i + 1).unwrap_or(rest.len());
        let line = rest[..line_len].trim_end_matches(['\r', '\n']);
        if line == "---" || line == "..." {
            closing_start = Some(pos);
            closing_after = Some(pos + line_len);
            break;
        }
        if line_len == 0 {
            break;
        }
        pos += line_len;
    }

    let (Some(yaml_end), Some(body_start)) = (closing_start, closing_after) else {
        return (None, 0);
    };

    let yaml_block = &text[first_line_end..yaml_end];
    let mut title = None;
    let mut aliases = Vec::new();
    let mut tags = Vec::new();
    let mut properties: Vec<FrontmatterProperty> = Vec::new();
    let mut active_prop_idx: Option<usize> = None;

    for raw_line in yaml_block.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        // Block sequence item (`- value`)
        if let Some(item_raw) = trimmed.strip_prefix("- ") {
            let val = unquote_yaml_scalar(item_raw.trim());
            if !val.is_empty()
                && let Some(idx) = active_prop_idx
                && let Some(prop) = properties.get_mut(idx)
            {
                let key_lower = prop.key.to_ascii_lowercase();
                let cleaned = if matches!(key_lower.as_str(), "tags" | "tag") {
                    val.trim_start_matches('#').to_string()
                } else {
                    val
                };
                if !cleaned.is_empty() {
                    if matches!(key_lower.as_str(), "tags" | "tag") {
                        tags.push(cleaned.clone());
                    } else if matches!(key_lower.as_str(), "aliases" | "alias") {
                        aliases.push(cleaned.clone());
                    }
                    match &mut prop.value {
                        FrontmatterValue::List(items) => items.push(cleaned),
                        _ => prop.value = FrontmatterValue::List(vec![cleaned]),
                    }
                }
            }
            continue;
        }

        // Top-level `key: value`
        if !raw_line.starts_with([' ', '\t'])
            && let Some((k_raw, v_raw)) = raw_line.split_once(':')
        {
            let key = k_raw.trim().to_string();
            let val = v_raw.trim();
            active_prop_idx = None;
            let key_lower = key.to_ascii_lowercase();

            if key_lower == "title" {
                let v = unquote_yaml_scalar(val);
                if !v.is_empty() {
                    title = Some(v.clone());
                    properties.push(FrontmatterProperty {
                        key,
                        value: FrontmatterValue::Scalar(v),
                    });
                }
                continue;
            }

            if matches!(key_lower.as_str(), "tags" | "tag" | "aliases" | "alias") {
                if val.is_empty() {
                    properties.push(FrontmatterProperty {
                        key,
                        value: FrontmatterValue::List(Vec::new()),
                    });
                    active_prop_idx = Some(properties.len() - 1);
                } else {
                    let parsed_items: Vec<String> = parse_yaml_inline_list(val)
                        .into_iter()
                        .map(|item| {
                            if matches!(key_lower.as_str(), "tags" | "tag") {
                                item.trim_start_matches('#').to_string()
                            } else {
                                item
                            }
                        })
                        .filter(|s| !s.is_empty())
                        .collect();
                    if matches!(key_lower.as_str(), "tags" | "tag") {
                        tags.extend(parsed_items.clone());
                    } else {
                        aliases.extend(parsed_items.clone());
                    }
                    if !parsed_items.is_empty() {
                        properties.push(FrontmatterProperty {
                            key,
                            value: FrontmatterValue::List(parsed_items),
                        });
                    }
                }
                continue;
            }

            // Generic YAML key
            if val.is_empty() {
                properties.push(FrontmatterProperty {
                    key,
                    value: FrontmatterValue::List(Vec::new()),
                });
                active_prop_idx = Some(properties.len() - 1);
            } else if val.starts_with('[') && val.ends_with(']') {
                let items = parse_yaml_inline_list(val);
                properties.push(FrontmatterProperty {
                    key,
                    value: FrontmatterValue::List(items),
                });
            } else {
                properties.push(FrontmatterProperty {
                    key,
                    value: FrontmatterValue::Scalar(unquote_yaml_scalar(val)),
                });
            }
        } else if let Some(idx) = active_prop_idx
            && let Some(prop) = properties.get_mut(idx)
            && matches!(&prop.value, FrontmatterValue::List(v) if v.is_empty())
        {
            prop.value = FrontmatterValue::Nested(
                pinara_core::tr!("editor.markdown.frontmatter_nested").to_string(),
            );
        }
    }

    // Filter out empty placeholder lists that were never populated.
    properties.retain(|p| !matches!(&p.value, FrontmatterValue::List(v) if v.is_empty()));

    let fm = Frontmatter {
        title,
        aliases,
        tags,
        properties,
        range: line_index.range(0, body_start),
        span: normalize_block_span(input, bom_len, 0, body_start),
    };
    (Some(fm), body_start)
}

fn unquote_yaml_scalar(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].to_string()
    } else {
        trimmed.to_string()
    }
}

fn parse_yaml_inline_list(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    let is_bracketed = trimmed.starts_with('[') && trimmed.ends_with(']');
    let inner = if is_bracketed {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };

    if is_bracketed || inner.contains(',') {
        // Respect quoted strings containing commas inside `[...]`.
        let mut items = Vec::new();
        let mut cur = String::new();
        let mut quote: Option<char> = None;
        for ch in inner.chars() {
            match quote {
                Some(q) if ch == q => {
                    quote = None;
                    cur.push(ch);
                }
                Some(_) => cur.push(ch),
                None if ch == '"' || ch == '\'' => {
                    quote = Some(ch);
                    cur.push(ch);
                }
                None if ch == ',' => {
                    let val = unquote_yaml_scalar(&cur);
                    if !val.is_empty() {
                        items.push(val);
                    }
                    cur.clear();
                }
                None => cur.push(ch),
            }
        }
        let tail = unquote_yaml_scalar(&cur);
        if !tail.is_empty() {
            items.push(tail);
        }
        items
    } else {
        inner
            .split_whitespace()
            .map(unquote_yaml_scalar)
            .filter(|s| !s.is_empty())
            .collect()
    }
}

fn heading_level_to_u8(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

enum Container {
    Root(Vec<Block>),
    Heading {
        level: u8,
        start: usize,
        inlines: Vec<Inline>,
        plain_text: String,
    },
    Paragraph {
        start: usize,
        inlines: Vec<Inline>,
    },
    CodeBlock {
        language: Option<String>,
        indented: bool,
        start: usize,
        code: String,
    },
    BlockQuote {
        start: usize,
        blocks: Vec<Block>,
    },
    List {
        ordered_start: Option<u64>,
        start: usize,
        items: Vec<ListItem>,
    },
    ListItem {
        start: usize,
        task_checked: Option<bool>,
        task_marker_span: Option<SourceSpan>,
        blocks: Vec<Block>,
        inline_buf: Vec<Inline>,
    },
    Table {
        start: usize,
        alignments: Vec<TableAlign>,
        headers: Vec<Vec<Inline>>,
        header_spans: Vec<SourceSpan>,
        rows: Vec<Vec<Vec<Inline>>>,
        row_spans: Vec<Vec<SourceSpan>>,
        in_head: bool,
        current_row: Vec<Vec<Inline>>,
        current_row_spans: Vec<SourceSpan>,
    },
    TableCell {
        start: usize,
        inlines: Vec<Inline>,
    },
    FootnoteDefinition {
        label: String,
        start: usize,
        blocks: Vec<Block>,
    },
    HtmlBlock {
        start: usize,
        raw: String,
    },
    Strong(Vec<Inline>),
    Emphasis(Vec<Inline>),
    Strikethrough(Vec<Inline>),
    Superscript(Vec<Inline>),
    Subscript(Vec<Inline>),
    Link {
        url: String,
        title: String,
        inlines: Vec<Inline>,
    },
    Image {
        url: String,
        alt: String,
    },
}

struct DocBuilder<'a> {
    input: &'a str,
    bom_len: usize,
    line_index: &'a LineIndex,
    stack: Vec<Container>,
    footnotes: Vec<FootnoteDef>,
    pending_text: String,
}

impl<'a> DocBuilder<'a> {
    fn new(input: &'a str, bom_len: usize, line_index: &'a LineIndex) -> Self {
        Self {
            input,
            bom_len,
            line_index,
            stack: vec![Container::Root(Vec::new())],
            footnotes: Vec::new(),
            pending_text: String::new(),
        }
    }

    fn span(&self, start: usize, end: usize) -> SourceSpan {
        normalize_block_span(self.input, self.bom_len, start, end)
    }

    fn raw_span(&self, start: usize, end: usize) -> SourceSpan {
        let s = (self.bom_len + start).min(self.input.len());
        let e = (self.bom_len + end).min(self.input.len()).max(s);
        SourceSpan::new(s, e)
    }

    fn table_cell_span(&self, start: usize, end: usize) -> SourceSpan {
        let bytes = self.input.as_bytes();
        let mut s = (self.bom_len + start).min(bytes.len());
        let mut e = (self.bom_len + end).min(bytes.len()).max(s);
        // Strip outer pipe delimiters if pulldown_cmark includes them on the edge.
        if s < e && bytes[s] == b'|' {
            s += 1;
        }
        if e > s && bytes[e - 1] == b'|' {
            e -= 1;
        }
        let inner_start = s;
        let inner_end = e;
        while s < e && matches!(bytes[s], b' ' | b'\t' | b'\r' | b'\n') {
            s += 1;
        }
        while e > s && matches!(bytes[e - 1], b' ' | b'\t' | b'\r' | b'\n') {
            e -= 1;
        }
        if s == e && inner_start < inner_end {
            // Empty cell: place insertion point inside the padding between `|` pipes.
            let mid = inner_start + (inner_end - inner_start) / 2;
            SourceSpan::new(mid, mid)
        } else {
            SourceSpan::new(s, e)
        }
    }

    fn flush_pending_text(&mut self) {
        if self.pending_text.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.pending_text);
        self.append_heading_plain(&text);
        let inside_link = self
            .stack
            .iter()
            .any(|c| matches!(c, Container::Link { .. }));
        let inlines = scan_inline_extensions(&text, inside_link);
        for inline in inlines {
            self.push_inline(inline);
        }
    }

    fn is_inside_code_or_html(&self) -> bool {
        matches!(
            self.stack.last(),
            Some(
                Container::CodeBlock { .. } | Container::HtmlBlock { .. } | Container::Image { .. }
            )
        )
    }

    fn handle_event(&mut self, event: Event<'_>, start: usize, end: usize) {
        // Consume the plain body before Markdown extensions can turn it into actions.
        if let Event::InlineHtml(close) = &event
            && close.starts_with("</")
        {
            let text = std::mem::take(&mut self.pending_text);
            if let Some(last) = self.inline_buffer().and_then(|buf| buf.last_mut())
                && let Inline::RawHtml(open) = last
                && let Some(span) = crate::html::styled_text(open, &text, close)
            {
                *last = span;
                self.append_heading_plain(&text);
                return;
            }
            self.pending_text = text;
        }
        if !matches!(event, Event::Text(_)) {
            self.flush_pending_text();
        }
        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => {
                    self.stack.push(Container::Heading {
                        level: heading_level_to_u8(level),
                        start,
                        inlines: Vec::new(),
                        plain_text: String::new(),
                    });
                }
                Tag::Paragraph => {
                    self.stack.push(Container::Paragraph {
                        start,
                        inlines: Vec::new(),
                    });
                }
                Tag::CodeBlock(kind) => {
                    let (language, indented) = match kind {
                        CodeBlockKind::Fenced(info) => {
                            let lang = info.split_whitespace().next().unwrap_or("").trim();
                            ((!lang.is_empty()).then(|| lang.to_string()), false)
                        }
                        CodeBlockKind::Indented => (None, true),
                    };
                    self.stack.push(Container::CodeBlock {
                        language,
                        indented,
                        start,
                        code: String::new(),
                    });
                }
                Tag::BlockQuote(_) => {
                    self.stack.push(Container::BlockQuote {
                        start,
                        blocks: Vec::new(),
                    });
                }
                Tag::List(ordered_start) => {
                    self.stack.push(Container::List {
                        ordered_start,
                        start,
                        items: Vec::new(),
                    });
                }
                Tag::Item => {
                    self.stack.push(Container::ListItem {
                        start,
                        task_checked: None,
                        task_marker_span: None,
                        blocks: Vec::new(),
                        inline_buf: Vec::new(),
                    });
                }
                Tag::Table(aligns) => {
                    self.stack.push(Container::Table {
                        start,
                        alignments: aligns.into_iter().map(TableAlign::from).collect(),
                        headers: Vec::new(),
                        header_spans: Vec::new(),
                        rows: Vec::new(),
                        row_spans: Vec::new(),
                        in_head: false,
                        current_row: Vec::new(),
                        current_row_spans: Vec::new(),
                    });
                }
                Tag::TableHead => {
                    if let Some(Container::Table {
                        in_head,
                        current_row,
                        current_row_spans,
                        ..
                    }) = self.stack.last_mut()
                    {
                        *in_head = true;
                        current_row.clear();
                        current_row_spans.clear();
                    }
                }
                Tag::TableRow => {
                    if let Some(Container::Table {
                        current_row,
                        current_row_spans,
                        ..
                    }) = self.stack.last_mut()
                    {
                        current_row.clear();
                        current_row_spans.clear();
                    }
                }
                Tag::TableCell => {
                    self.stack.push(Container::TableCell {
                        start,
                        inlines: Vec::new(),
                    });
                }
                Tag::FootnoteDefinition(label) => {
                    self.stack.push(Container::FootnoteDefinition {
                        label: label.to_string(),
                        start,
                        blocks: Vec::new(),
                    });
                }
                Tag::HtmlBlock => {
                    self.stack.push(Container::HtmlBlock {
                        start,
                        raw: String::new(),
                    });
                }
                Tag::Strong => self.stack.push(Container::Strong(Vec::new())),
                Tag::Emphasis => self.stack.push(Container::Emphasis(Vec::new())),
                Tag::Strikethrough => self.stack.push(Container::Strikethrough(Vec::new())),
                Tag::Superscript => self.stack.push(Container::Superscript(Vec::new())),
                Tag::Subscript => self.stack.push(Container::Subscript(Vec::new())),
                Tag::Link {
                    dest_url, title, ..
                } => {
                    self.stack.push(Container::Link {
                        url: dest_url.to_string(),
                        title: title.to_string(),
                        inlines: Vec::new(),
                    });
                }
                Tag::Image { dest_url, .. } => {
                    self.stack.push(Container::Image {
                        url: dest_url.to_string(),
                        alt: String::new(),
                    });
                }
                _ => {}
            },
            Event::End(tag_end) => match tag_end {
                TagEnd::Heading(_) => {
                    if let Some(Container::Heading {
                        level,
                        start: h_start,
                        inlines,
                        plain_text,
                    }) = self.stack.pop()
                    {
                        let span = self.span(h_start, end);
                        self.push_block(Block::Heading {
                            level,
                            plain_text: plain_text.trim().to_string(),
                            inlines,
                            range: self.line_index.range(h_start, end),
                            span,
                        });
                    }
                }
                TagEnd::Paragraph => {
                    if let Some(Container::Paragraph {
                        start: p_start,
                        inlines,
                    }) = self.stack.pop()
                    {
                        let trimmed = trim_edge_breaks(inlines);
                        if !trimmed.is_empty() {
                            let span = self.span(p_start, end);
                            self.push_block(Block::Paragraph {
                                inlines: trimmed,
                                range: self.line_index.range(p_start, end),
                                span,
                            });
                        }
                    }
                }
                TagEnd::CodeBlock => {
                    if let Some(Container::CodeBlock {
                        language,
                        indented,
                        start: c_start,
                        code,
                    }) = self.stack.pop()
                    {
                        let range = self.line_index.range(c_start, end);
                        let span = if indented {
                            normalize_indented_code_span(self.input, self.bom_len, c_start, end)
                        } else {
                            self.span(c_start, end)
                        };
                        let lower_lang = language.as_deref().map(str::to_ascii_lowercase);
                        if matches!(
                            lower_lang.as_deref(),
                            Some("math") | Some("latex") | Some("katex")
                        ) {
                            self.push_block(Block::DisplayMath {
                                latex: code.trim().to_string(),
                                range,
                                span,
                            });
                        } else if matches!(lower_lang.as_deref(), Some("mermaid") | Some("mmd")) {
                            self.push_block(Block::Mermaid { code, range, span });
                        } else {
                            self.push_block(Block::CodeBlock {
                                language,
                                code,
                                indented,
                                notice: None,
                                range,
                                span,
                            });
                        }
                    }
                }
                TagEnd::BlockQuote(_) => {
                    if let Some(Container::BlockQuote {
                        start: q_start,
                        blocks,
                    }) = self.stack.pop()
                    {
                        let range = self.line_index.range(q_start, end);
                        let span = self.span(q_start, end);
                        let block = try_upgrade_callout(blocks, range, span);
                        self.push_block(block);
                    }
                }
                TagEnd::List(_) => {
                    if let Some(Container::List {
                        ordered_start,
                        start: l_start,
                        items,
                    }) = self.stack.pop()
                    {
                        let span = self.span(l_start, end);
                        self.push_block(Block::List {
                            ordered_start,
                            items,
                            range: self.line_index.range(l_start, end),
                            span,
                        });
                    }
                }
                TagEnd::Item => {
                    if let Some(Container::ListItem {
                        start: i_start,
                        task_checked,
                        task_marker_span,
                        mut blocks,
                        inline_buf,
                    }) = self.stack.pop()
                    {
                        let range = self.line_index.range(i_start, end);
                        let span = self.span(i_start, end);
                        let trimmed = trim_edge_breaks(inline_buf);
                        if !trimmed.is_empty() {
                            blocks.insert(
                                0,
                                Block::Paragraph {
                                    inlines: trimmed,
                                    range,
                                    span,
                                },
                            );
                        }
                        if let Some(Container::List { items, .. }) = self.stack.last_mut() {
                            items.push(ListItem {
                                task_checked,
                                task_marker_span,
                                blocks,
                                range,
                            });
                        }
                    }
                }
                TagEnd::TableHead => {
                    if let Some(Container::Table {
                        in_head,
                        headers,
                        header_spans,
                        current_row,
                        current_row_spans,
                        ..
                    }) = self.stack.last_mut()
                    {
                        *headers = std::mem::take(current_row);
                        *header_spans = std::mem::take(current_row_spans);
                        *in_head = false;
                    }
                }
                TagEnd::TableRow => {
                    if let Some(Container::Table {
                        in_head,
                        rows,
                        row_spans,
                        current_row,
                        current_row_spans,
                        ..
                    }) = self.stack.last_mut()
                        && !*in_head
                        && !current_row.is_empty()
                    {
                        rows.push(std::mem::take(current_row));
                        row_spans.push(std::mem::take(current_row_spans));
                    }
                }
                TagEnd::TableCell => {
                    if let Some(Container::TableCell {
                        start: c_start,
                        inlines,
                    }) = self.stack.pop()
                    {
                        let cell_span = self.table_cell_span(c_start, end);
                        if let Some(Container::Table {
                            current_row,
                            current_row_spans,
                            ..
                        }) = self.stack.last_mut()
                        {
                            current_row.push(inlines);
                            current_row_spans.push(cell_span);
                        }
                    }
                }
                TagEnd::Table => {
                    if let Some(Container::Table {
                        start: t_start,
                        alignments,
                        headers,
                        header_spans,
                        rows,
                        row_spans,
                        ..
                    }) = self.stack.pop()
                    {
                        let span = self.span(t_start, end);
                        self.push_block(Block::Table {
                            alignments,
                            headers,
                            header_spans,
                            rows,
                            row_spans,
                            range: self.line_index.range(t_start, end),
                            span,
                        });
                    }
                }
                TagEnd::FootnoteDefinition => {
                    if let Some(Container::FootnoteDefinition {
                        label,
                        start: f_start,
                        blocks,
                    }) = self.stack.pop()
                    {
                        let span = self.span(f_start, end);
                        self.footnotes.push(FootnoteDef {
                            label,
                            blocks,
                            range: self.line_index.range(f_start, end),
                            span,
                        });
                    }
                }
                TagEnd::HtmlBlock => {
                    if let Some(Container::HtmlBlock {
                        start: h_start,
                        raw,
                    }) = self.stack.pop()
                    {
                        let range = self.line_index.range(h_start, end);
                        let span = self.span(h_start, end);
                        self.push_block(match crate::html::paragraph(&raw) {
                            Some(inlines) => Block::Paragraph {
                                inlines,
                                range,
                                span,
                            },
                            None => Block::RawHtml { raw, range, span },
                        });
                    }
                }
                TagEnd::Strong => {
                    if let Some(Container::Strong(c)) = self.stack.pop() {
                        self.push_inline(Inline::Strong(c));
                    }
                }
                TagEnd::Emphasis => {
                    if let Some(Container::Emphasis(c)) = self.stack.pop() {
                        self.push_inline(Inline::Emphasis(c));
                    }
                }
                TagEnd::Strikethrough => {
                    if let Some(Container::Strikethrough(c)) = self.stack.pop() {
                        self.push_inline(Inline::Strikethrough(c));
                    }
                }
                TagEnd::Superscript => {
                    if let Some(Container::Superscript(c)) = self.stack.pop() {
                        self.push_inline(Inline::Superscript(c));
                    }
                }
                TagEnd::Subscript => {
                    if let Some(Container::Subscript(c)) = self.stack.pop() {
                        self.push_inline(Inline::Subscript(c));
                    }
                }
                TagEnd::Link => {
                    if let Some(Container::Link {
                        url,
                        title,
                        inlines,
                    }) = self.stack.pop()
                    {
                        let external = is_external_url(&url);
                        self.push_inline(Inline::Link {
                            url,
                            title,
                            inlines,
                            is_external: external,
                        });
                    }
                }
                TagEnd::Image => {
                    if let Some(Container::Image { url, alt }) = self.stack.pop() {
                        let remote = is_external_url(&url);
                        self.push_inline(Inline::Image {
                            url,
                            alt,
                            is_remote: remote,
                        });
                    }
                }
                _ => {}
            },
            Event::Text(txt) => {
                if let Some(Container::CodeBlock { code, .. }) = self.stack.last_mut() {
                    code.push_str(&txt);
                    return;
                }
                if let Some(Container::Image { alt, .. }) = self.stack.last_mut() {
                    alt.push_str(&txt);
                    return;
                }
                if let Some(Container::HtmlBlock { raw, .. }) = self.stack.last_mut() {
                    raw.push_str(&txt);
                    return;
                }
                self.pending_text.push_str(&txt);
            }
            Event::Code(code) => {
                if let Some(Container::Image { alt, .. }) = self.stack.last_mut() {
                    alt.push_str(&code);
                    return;
                }
                self.append_heading_plain(&code);
                self.push_inline(Inline::InlineCode(code.to_string()));
            }
            Event::InlineMath(math) => {
                self.append_heading_plain(&math);
                self.push_inline(Inline::Math(math.trim().to_string()));
            }
            Event::DisplayMath(math) => {
                let range = self.line_index.range(start, end);
                let span = self.span(start, end);
                let latex = math.trim().to_string();
                // pulldown-cmark frequently emits `DisplayMath` inside an open `Paragraph`.
                // Split the paragraph around the centered DisplayMath block cleanly.
                if matches!(self.stack.last(), Some(Container::Paragraph { .. })) {
                    if let Some(Container::Paragraph {
                        start: p_start,
                        inlines,
                    }) = self.stack.pop()
                    {
                        let before = trim_edge_breaks(inlines);
                        if !before.is_empty() {
                            let before_span = self.span(p_start, start);
                            self.push_block(Block::Paragraph {
                                inlines: before,
                                range: self.line_index.range(p_start, start),
                                span: before_span,
                            });
                        }
                        self.push_block(Block::DisplayMath { latex, range, span });
                        self.stack.push(Container::Paragraph {
                            start: end,
                            inlines: Vec::new(),
                        });
                    }
                } else {
                    self.push_block(Block::DisplayMath { latex, range, span });
                }
            }
            Event::Html(html) => {
                if let Some(Container::HtmlBlock { raw, .. }) = self.stack.last_mut() {
                    raw.push_str(&html);
                } else {
                    let span = self.span(start, end);
                    self.push_block(Block::RawHtml {
                        raw: html.to_string(),
                        range: self.line_index.range(start, end),
                        span,
                    });
                }
            }
            Event::InlineHtml(html) => {
                if crate::html::is_break(&html) {
                    self.append_heading_plain(" ");
                    self.push_inline(Inline::HardBreak);
                } else {
                    self.push_inline(Inline::RawHtml(html.to_string()));
                }
            }
            Event::SoftBreak => {
                if !self.is_inside_code_or_html() {
                    self.append_heading_plain(" ");
                    self.push_inline(Inline::SoftBreak);
                }
            }
            Event::HardBreak => {
                if !self.is_inside_code_or_html() {
                    self.append_heading_plain(" ");
                    self.push_inline(Inline::HardBreak);
                }
            }
            Event::Rule => {
                let span = self.span(start, end);
                self.push_block(Block::ThematicBreak {
                    range: self.line_index.range(start, end),
                    span,
                });
            }
            Event::TaskListMarker(checked) => {
                let marker_span = self.raw_span(start, end);
                if let Some(Container::ListItem {
                    task_checked,
                    task_marker_span,
                    ..
                }) = self.stack.last_mut()
                {
                    *task_checked = Some(checked);
                    *task_marker_span = Some(marker_span);
                }
            }
            Event::FootnoteReference(label) => {
                self.push_inline(Inline::FootnoteRef(label.to_string()));
            }
        }
    }

    fn append_heading_plain(&mut self, text: &str) {
        for container in self.stack.iter_mut().rev() {
            if let Container::Heading { plain_text, .. } = container {
                plain_text.push_str(text);
                break;
            }
        }
    }

    fn push_inline(&mut self, inline: Inline) {
        if let Some(buffer) = self.inline_buffer() {
            buffer.push(inline);
        }
    }

    fn inline_buffer(&mut self) -> Option<&mut Vec<Inline>> {
        match self.stack.last_mut() {
            Some(Container::Heading { inlines, .. })
            | Some(Container::Paragraph { inlines, .. })
            | Some(Container::TableCell { inlines, .. })
            | Some(Container::Strong(inlines))
            | Some(Container::Emphasis(inlines))
            | Some(Container::Strikethrough(inlines))
            | Some(Container::Superscript(inlines))
            | Some(Container::Subscript(inlines))
            | Some(Container::Link { inlines, .. }) => Some(inlines),
            Some(Container::ListItem { inline_buf, .. }) => Some(inline_buf),
            _ => None,
        }
    }

    fn push_block(&mut self, block: Block) {
        match self.stack.last_mut() {
            Some(Container::Root(blocks))
            | Some(Container::BlockQuote { blocks, .. })
            | Some(Container::FootnoteDefinition { blocks, .. }) => blocks.push(block),
            Some(Container::ListItem {
                blocks, inline_buf, ..
            }) => {
                let flushed = trim_edge_breaks(std::mem::take(inline_buf));
                if !flushed.is_empty() {
                    blocks.push(Block::Paragraph {
                        inlines: flushed,
                        range: LineRange::default(),
                        span: SourceSpan::default(),
                    });
                }
                blocks.push(block);
            }
            _ => {}
        }
    }

    fn finish(mut self) -> (Vec<Block>, Vec<FootnoteDef>) {
        self.flush_pending_text();
        let blocks = match self.stack.drain(..).next() {
            Some(Container::Root(blocks)) => blocks,
            _ => Vec::new(),
        };
        (blocks, self.footnotes)
    }
}

fn trim_edge_breaks(mut inlines: Vec<Inline>) -> Vec<Inline> {
    while matches!(inlines.first(), Some(Inline::SoftBreak | Inline::HardBreak)) {
        inlines.remove(0);
    }
    while matches!(inlines.last(), Some(Inline::SoftBreak | Inline::HardBreak)) {
        inlines.pop();
    }
    inlines
}

/// Detects Obsidian / GitHub callout syntax (`> [!type][+-]? Optional Title`) on a blockquote.
fn try_upgrade_callout(mut blocks: Vec<Block>, range: LineRange, span: SourceSpan) -> Block {
    let Some(Block::Paragraph {
        inlines: first_inlines,
        range: first_range,
        span: first_span,
    }) = blocks.first()
    else {
        return Block::BlockQuote {
            blocks,
            range,
            span,
        };
    };

    let Some(Inline::Text(first_text)) = first_inlines.first() else {
        return Block::BlockQuote {
            blocks,
            range,
            span,
        };
    };

    let trimmed = first_text.trim_start();
    let Some(after_open) = trimmed.strip_prefix("[!") else {
        return Block::BlockQuote {
            blocks,
            range,
            span,
        };
    };
    let Some(close_idx) = after_open.find(']') else {
        return Block::BlockQuote {
            blocks,
            range,
            span,
        };
    };

    let raw_type = after_open[..close_idx].trim();
    if raw_type.is_empty() || raw_type.contains('\n') {
        return Block::BlockQuote {
            blocks,
            range,
            span,
        };
    }

    let raw_type_owned = raw_type.to_string();
    let kind = CalloutKind::from_keyword(&raw_type_owned);
    let mut after_bracket = &after_open[close_idx + 1..];

    let foldable = if let Some(rest) = after_bracket.strip_prefix('+') {
        after_bracket = rest;
        Some(false) // foldable, expanded by default
    } else if let Some(rest) = after_bracket.strip_prefix('-') {
        after_bracket = rest;
        Some(true) // foldable, collapsed by default
    } else {
        None
    };

    // Only accept valid marker boundary: end-of-text, whitespace, or newline.
    if !after_bracket.is_empty() && !after_bracket.starts_with(char::is_whitespace) {
        return Block::BlockQuote {
            blocks,
            range,
            span,
        };
    }

    let first_line_rest = after_bracket.trim_start_matches([' ', '\t']);
    let mut title_inlines = Vec::new();
    let mut body_first_inlines = Vec::new();
    let mut in_title = true;

    if !first_line_rest.is_empty() {
        title_inlines.push(Inline::Text(first_line_rest.to_string()));
    }

    let first_range = *first_range;
    let first_span = *first_span;
    let orig_first_inlines = match blocks.remove(0) {
        Block::Paragraph { inlines, .. } => inlines,
        _ => Vec::new(),
    };

    for inline in orig_first_inlines.into_iter().skip(1) {
        if in_title {
            match inline {
                Inline::SoftBreak | Inline::HardBreak => {
                    in_title = false;
                }
                other => title_inlines.push(other),
            }
        } else {
            body_first_inlines.push(inline);
        }
    }

    if title_inlines.is_empty() {
        title_inlines.push(Inline::Text(kind.default_title().to_string()));
    }

    let body_first_inlines = trim_edge_breaks(body_first_inlines);
    if !body_first_inlines.is_empty() {
        blocks.insert(
            0,
            Block::Paragraph {
                inlines: body_first_inlines,
                range: first_range,
                span: first_span,
            },
        );
    }

    Block::Callout {
        kind,
        raw_type: raw_type_owned,
        title: title_inlines,
        foldable,
        blocks,
        range,
        span,
    }
}

/// Scans plain text for `![[embed]]`, `[[wikilink]]`, `==highlight==`, and `#tag`.
fn scan_inline_extensions(text: &str, inside_link: bool) -> Vec<Inline> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut plain_start = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        // 1. `![[embed]]`
        if !inside_link
            && text[i..].starts_with("![[")
            && let Some(close_rel) = text[i + 3..].find("]]")
        {
            let inner = &text[i + 3..i + 3 + close_rel];
            if !inner.is_empty() && !inner.contains('\n') {
                if plain_start < i {
                    out.push(Inline::Text(text[plain_start..i].to_string()));
                }
                let (target_path, _, alt) = parse_wikilink_inner(inner);
                out.push(Inline::WikiEmbed {
                    raw_target: inner.to_string(),
                    target_path,
                    alt,
                });
                i += 3 + close_rel + 2;
                plain_start = i;
                continue;
            }
        }

        // 2. `[[wikilink]]`
        if !inside_link
            && text[i..].starts_with("[[")
            && let Some(close_rel) = text[i + 2..].find("]]")
        {
            let inner = &text[i + 2..i + 2 + close_rel];
            if !inner.is_empty() && !inner.contains('\n') {
                if plain_start < i {
                    out.push(Inline::Text(text[plain_start..i].to_string()));
                }
                let (target_path, target_heading, alias) = parse_wikilink_inner(inner);
                let display = alias.unwrap_or_else(|| {
                    if let Some(h) = &target_heading {
                        if target_path.is_empty() {
                            format!("#{h}")
                        } else {
                            format!("{target_path} > {h}")
                        }
                    } else {
                        target_path.clone()
                    }
                });
                out.push(Inline::WikiLink {
                    raw_target: inner.to_string(),
                    target_path,
                    target_heading,
                    display,
                });
                i += 2 + close_rel + 2;
                plain_start = i;
                continue;
            }
        }

        // 3. `==highlight==`
        if text[i..].starts_with("==")
            && let Some(close_rel) = text[i + 2..].find("==")
        {
            let inner = &text[i + 2..i + 2 + close_rel];
            if !inner.is_empty() && !inner.contains('\n') {
                if plain_start < i {
                    out.push(Inline::Text(text[plain_start..i].to_string()));
                }
                out.push(Inline::Highlight(vec![Inline::Text(inner.to_string())]));
                i += 2 + close_rel + 2;
                plain_start = i;
                continue;
            }
        }

        // 4. Intraword `^sup^` (skipping `[^footnote]`)
        if bytes[i] == b'^'
            && (i == 0 || bytes[i - 1] != b'[')
            && let Some(close_rel) = text[i + 1..].find('^')
        {
            let inner = &text[i + 1..i + 1 + close_rel];
            if !inner.is_empty() && !inner.contains(char::is_whitespace) && inner.len() <= 24 {
                if plain_start < i {
                    out.push(Inline::Text(text[plain_start..i].to_string()));
                }
                out.push(Inline::Superscript(vec![Inline::Text(inner.to_string())]));
                i += 1 + close_rel + 1;
                plain_start = i;
                continue;
            }
        }

        // 5. Intraword `~sub~` (skipping `~~strike~~`)
        if bytes[i] == b'~'
            && !text[i..].starts_with("~~")
            && let Some(close_rel) = text[i + 1..].find('~')
        {
            let inner = &text[i + 1..i + 1 + close_rel];
            if !inner.is_empty() && !inner.contains(char::is_whitespace) && inner.len() <= 24 {
                if plain_start < i {
                    out.push(Inline::Text(text[plain_start..i].to_string()));
                }
                out.push(Inline::Subscript(vec![Inline::Text(inner.to_string())]));
                i += 1 + close_rel + 1;
                plain_start = i;
                continue;
            }
        }

        // 6. Inline `#tag`
        if bytes[i] == b'#' && !inside_link {
            let prev_char = text[..i].chars().next_back();
            let valid_boundary = prev_char.is_none_or(|c| {
                c.is_whitespace() || matches!(c, '（' | '(' | '，' | ',' | '、' | '；' | ';')
            });
            if valid_boundary && let Some((tag_str, tag_end)) = parse_inline_tag(text, i) {
                if plain_start < i {
                    out.push(Inline::Text(text[plain_start..i].to_string()));
                }
                out.push(Inline::Tag(tag_str));
                i = tag_end;
                plain_start = i;
                continue;
            }
        }

        let step = text[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        i += step;
    }

    if plain_start < text.len() {
        out.push(Inline::Text(text[plain_start..].to_string()));
    }

    out
}

fn parse_inline_tag(text: &str, hash_idx: usize) -> Option<(String, usize)> {
    let after = &text[hash_idx + 1..];
    let mut end_rel = 0usize;
    let mut has_non_digit = false;

    for (idx, ch) in after.char_indices() {
        let allowed = ch.is_alphanumeric() || matches!(ch, '_' | '-' | '/');
        if !allowed {
            break;
        }
        if !ch.is_ascii_digit() {
            has_non_digit = true;
        }
        end_rel = idx + ch.len_utf8();
    }

    if end_rel == 0 || !has_non_digit {
        return None;
    }

    let raw_tag = &after[..end_rel];
    if matches!(raw_tag.len(), 3 | 6 | 8) && raw_tag.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }

    let trimmed = raw_tag.trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    Some((trimmed.to_string(), hash_idx + 1 + trimmed.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_formatting_produces_passive_text_and_preserves_source_lines() {
        let md = "# H<sub>2</sub>O<br/>键盘\n\n按 <KBD>Ctrl &amp; P</kbd>，<mark>![[ignore.png]]</mark>。\n\n<p><strong>&lt;img&gt; &amp;lt;</strong><BR />m<sup>2</sup></p>";
        let doc = MarkdownDocument::parse(md);
        assert_eq!(doc.headings[0].text, "H2O 键盘");
        let Block::Paragraph { inlines, .. } = &doc.blocks[1] else {
            panic!("expected inline HTML in a paragraph");
        };
        assert!(inlines.contains(&Inline::InlineCode("Ctrl & P".into())));
        assert!(inlines.contains(&Inline::Highlight(vec![Inline::Text(
            "![[ignore.png]]".into()
        )])));
        assert!(doc.collect_local_image_targets().is_empty());
        let html_start = md.find("<p>").expect("html paragraph start");
        assert_eq!(
            doc.blocks[2],
            Block::Paragraph {
                inlines: vec![
                    Inline::Strong(vec![Inline::Text("<img> &lt;".into())]),
                    Inline::HardBreak,
                    Inline::Text("m".into()),
                    Inline::Superscript(vec![Inline::Text("2".into())])
                ],
                range: LineRange {
                    start_line: 5,
                    end_line: 5
                },
                span: SourceSpan::new(html_start, md.len()),
            }
        );
    }

    #[test]
    fn unsupported_html_preserves_source_and_registers_no_resources() {
        for raw in [
            "<p><b>ok</b><img src='https://example.invalid/a.png'></p>",
            "<p><b onclick='action()'>click</b></p>",
            "<p><em>mixed</strong></p>",
            "<p><a href='file:///note'>note</a></p>",
            "<script>const label = 'sample';</script>",
            "<iframe src='local.html'></iframe>",
        ] {
            let doc = MarkdownDocument::parse(raw);
            assert!(
                matches!(&doc.blocks[..], [Block::RawHtml { raw: source, .. }] if source == raw)
            );
            assert!(doc.collect_remote_image_targets().is_empty());
            assert!(doc.collect_local_image_targets().is_empty());
        }
        let doc =
            MarkdownDocument::parse("前 <br title='换行'><img src='local.png'> 后 `<b>x</b>`");
        let Block::Paragraph { inlines, .. } = &doc.blocks[0] else {
            panic!("expected paragraph");
        };
        assert!(inlines.contains(&Inline::RawHtml("<br title='换行'>".into())));
        assert!(inlines.contains(&Inline::RawHtml("<img src='local.png'>".into())));
        assert!(inlines.contains(&Inline::InlineCode("<b>x</b>".into())));
    }

    #[test]
    fn splits_local_and_remote_image_targets_without_duplicates() {
        let md = "- 本地：![[assets/a.png|标识]]\n- 远程：![远程](https://example.com/图.png)\n\n\
                  > ![again](https://example.com/图.png) ![l](img/b.jpg)\n\n\
                  | c |\n|---|\n| ![t](HTTP://cdn.test/x.webp) |\n";
        let doc = MarkdownDocument::parse(md);
        assert_eq!(
            doc.collect_local_image_targets(),
            vec!["assets/a.png".to_string(), "img/b.jpg".to_string()]
        );
        assert_eq!(
            doc.collect_remote_image_targets(),
            vec![
                "https://example.com/图.png".to_string(),
                "HTTP://cdn.test/x.webp".to_string()
            ]
        );
    }

    #[test]
    fn parses_reference_style_note_with_frontmatter_callouts_math_and_wikilinks() {
        let md = r#"---
aliases:
  - 000与111的后验概率
  - 收到0 01 010的后验概率
tags: [信息论, BSC, 贝叶斯公式, 例题]
---

# 二元对称信道：重复码后验概率例题

> [!abstract] 题目
> 信源只会以相同的先验概率发送两个码字 $x_1 = 000$、$x_2 = 111$；接收端逐步收到 `0`、`01`、`010`。

## 1. 原始条件

$$
q(x_1) = q(x_2) = \frac{1}{2}, \quad x_1 = 000, \quad x_2 = 111.
$$

解题所用的[[贝叶斯公式]]：

$$
\boxed{p(x_i \mid y) = \frac{p(y \mid x_i) q(x_i)}{\sum_{k=1}^{2} p(y \mid x_k) q(x_k)}}.
$$
"#;
        let doc = MarkdownDocument::parse(md);
        let fm = doc.frontmatter.expect("frontmatter should parse");
        assert_eq!(
            fm.aliases,
            vec!["000与111的后验概率", "收到0 01 010的后验概率"]
        );
        assert_eq!(fm.tags, vec!["信息论", "BSC", "贝叶斯公式", "例题"]);
        assert_eq!(fm.properties[0].key, "aliases");
        assert_eq!(fm.properties[1].key, "tags");

        assert!(matches!(
            &doc.blocks[0],
            Block::Heading { level: 1, plain_text, .. } if plain_text.contains("二元对称信道")
        ));

        match &doc.blocks[1] {
            Block::Callout {
                kind,
                title,
                blocks,
                ..
            } => {
                assert_eq!(*kind, CalloutKind::Abstract);
                assert_eq!(title, &vec![Inline::Text("题目".to_string())]);
                assert_eq!(blocks.len(), 1);
            }
            other => panic!("expected Callout, got {other:?}"),
        }

        let display_math_count = doc
            .blocks
            .iter()
            .filter(|b| matches!(b, Block::DisplayMath { .. }))
            .count();
        assert_eq!(display_math_count, 2);
    }

    #[test]
    fn parses_math_fence_and_highlight_and_table_alignment() {
        let md = "重要 ==结论== 如下：\n\n```math\nE = mc^2\n```\n\n| 左 | 中 | 右 |\n| :--- | :---: | ---: |\n| a | b | 1 |\n";
        let doc = MarkdownDocument::parse(md);
        assert!(matches!(&doc.blocks[1], Block::DisplayMath { latex, .. } if latex == "E = mc^2"));
        match &doc.blocks[2] {
            Block::Table { alignments, .. } => {
                assert_eq!(
                    alignments,
                    &vec![TableAlign::Left, TableAlign::Center, TableAlign::Right]
                );
            }
            other => panic!("expected Table, got {other:?}"),
        }
    }

    #[test]
    fn parses_mermaid_fence_into_dedicated_mermaid_block() {
        let md = "```mermaid\nflowchart LR\n  Editor --> Daemon --> IndexSQLite\n```\n";
        let doc = MarkdownDocument::parse(md);
        assert!(doc.has_mermaid());
        assert!(doc.blocks.iter().any(|b| matches!(
            b,
            Block::Mermaid { code, .. } if code.contains("IndexSQLite")
        )));

        let plain = MarkdownDocument::parse("# 标题\n\n```rust\nfn main() {}\n```\n");
        assert!(!plain.has_mermaid());
    }

    #[test]
    fn records_exact_utf8_source_spans_for_all_top_level_blocks_and_bom_crlf() {
        let md = "\u{FEFF}---\r\ntags: [信息论, 例题]\r\n---\r\n\r\n\
                  # 二元对称信道\r\n\r\n\
                  > [!abstract] 题目\r\n\
                  > 码字 $x_1 = 000$ 与 $x_2 = 111$。\r\n\r\n\
                  $$\r\n\
                  p(01\\mid x_2) = P(1-P).\r\n\
                  $$\r\n\r\n\
                  前文\r\n\
                  $$\r\n\
                  E = mc^2\r\n\
                  $$\r\n\
                  后文\r\n\r\n\
                  - 项目一\r\n\
                  - 项目二\r\n\r\n\
                  | 列一 | 列二 |\r\n\
                  | --- | --- |\r\n\
                  | 甲 | 乙 |\r\n\r\n\
                  ---\r\n\r\n\
                  ```rust\r\n\
                  let x = 1;\r\n\
                  ```\r\n\r\n\
                  [^1]: 脚注说明\r\n";

        let doc = MarkdownDocument::parse(md);
        let fm = doc.frontmatter.as_ref().expect("frontmatter");
        assert_eq!(
            fm.span.slice(md),
            Some("---\r\ntags: [信息论, 例题]\r\n---")
        );

        let slices: Vec<&str> = doc
            .blocks
            .iter()
            .map(|b| b.span().slice(md).expect("valid UTF-8 block span"))
            .collect();
        assert_eq!(slices[0], "# 二元对称信道");
        assert_eq!(
            slices[1],
            "> [!abstract] 题目\r\n> 码字 $x_1 = 000$ 与 $x_2 = 111$。"
        );
        assert_eq!(slices[2], "$$\r\np(01\\mid x_2) = P(1-P).\r\n$$");
        assert_eq!(slices[3], "前文");
        assert_eq!(slices[4], "$$\r\nE = mc^2\r\n$$");
        assert_eq!(slices[5], "后文");
        assert_eq!(slices[6], "- 项目一\r\n- 项目二");
        assert_eq!(slices[7], "| 列一 | 列二 |\r\n| --- | --- |\r\n| 甲 | 乙 |");
        assert_eq!(slices[8], "---");
        assert_eq!(slices[9], "```rust\r\nlet x = 1;\r\n```");

        // All top-level block spans must be strictly non-overlapping and monotonically ordered.
        for pair in doc.blocks.windows(2) {
            assert!(
                pair[0].span().end <= pair[1].span().start,
                "overlapping block spans: {:?} vs {:?}",
                pair[0].span(),
                pair[1].span()
            );
        }

        assert_eq!(doc.footnotes.len(), 1);
        assert_eq!(doc.footnotes[0].span.slice(md), Some("[^1]: 脚注说明"));
    }

    #[test]
    fn records_exact_task_marker_and_table_cell_spans() {
        let md = "\u{feff}| 模块 | 数据库 | 可重建 |\n| --- | --- | --- |\n| 持久状态与恢复 | `state.sqlite` | 否 |\n| 全文索引 |  | 是 |\n\n- [x] SQLite FTS5\n- [ ] S3 规则\n";
        let doc = MarkdownDocument::parse(md);

        match &doc.blocks[0] {
            Block::Table {
                header_spans,
                row_spans,
                ..
            } => {
                assert_eq!(header_spans.len(), 3);
                assert_eq!(header_spans[0].slice(md), Some("模块"));
                assert_eq!(header_spans[1].slice(md), Some("数据库"));
                assert_eq!(header_spans[2].slice(md), Some("可重建"));
                assert_eq!(row_spans.len(), 2);
                assert_eq!(row_spans[0][0].slice(md), Some("持久状态与恢复"));
                assert_eq!(row_spans[0][1].slice(md), Some("`state.sqlite`"));
                assert_eq!(row_spans[0][2].slice(md), Some("否"));
                // Empty cell has a valid empty insertion span inside padding.
                assert_eq!(row_spans[1][1].slice(md), Some(""));
                assert_eq!(row_spans[1][2].slice(md), Some("是"));
            }
            other => panic!("expected Table, got {other:?}"),
        }

        match &doc.blocks[1] {
            Block::List { items, .. } => {
                assert_eq!(items.len(), 2);
                assert_eq!(items[0].task_checked, Some(true));
                assert_eq!(
                    items[0].task_marker_span.and_then(|s| s.slice(md)),
                    Some("[x]")
                );
                assert_eq!(items[1].task_checked, Some(false));
                assert_eq!(
                    items[1].task_marker_span.and_then(|s| s.slice(md)),
                    Some("[ ]")
                );
            }
            other => panic!("expected List, got {other:?}"),
        }
    }

    #[test]
    fn distinguishes_indented_and_fenced_code_blocks_with_exact_spans() {
        let md = "    # 任务三（实验 10）  3 dB 截止频率\n\n在 MATLAB 中运行 `run_task3;`。\n\n\tlet x = 1;\n\n\tlet y = 2;\n\n```\nplain fence\n```\n\n```rust\nfn main() {}\n```\n";
        let doc = MarkdownDocument::parse(md);
        assert_eq!(doc.blocks.len(), 5);

        match &doc.blocks[0] {
            Block::CodeBlock {
                language,
                code,
                indented,
                span,
                ..
            } => {
                assert!(*indented);
                assert!(language.is_none());
                assert_eq!(code, "# 任务三（实验 10）  3 dB 截止频率\n");
                assert_eq!(
                    span.slice(md),
                    Some("    # 任务三（实验 10）  3 dB 截止频率")
                );
            }
            other => panic!("expected indented CodeBlock, got {other:?}"),
        }

        assert!(matches!(&doc.blocks[1], Block::Paragraph { .. }));

        match &doc.blocks[2] {
            Block::CodeBlock {
                language,
                code,
                indented,
                span,
                ..
            } => {
                assert!(*indented);
                assert!(language.is_none());
                assert_eq!(code, "let x = 1;\n\nlet y = 2;\n");
                assert_eq!(span.slice(md), Some("\tlet x = 1;\n\n\tlet y = 2;"));
            }
            other => panic!("expected tab-indented CodeBlock, got {other:?}"),
        }

        match &doc.blocks[3] {
            Block::CodeBlock {
                language, indented, ..
            } => {
                assert!(!*indented);
                assert!(language.is_none());
            }
            other => panic!("expected plain fenced CodeBlock, got {other:?}"),
        }

        match &doc.blocks[4] {
            Block::CodeBlock {
                language, indented, ..
            } => {
                assert!(!*indented);
                assert_eq!(language.as_deref(), Some("rust"));
            }
            other => panic!("expected rust fenced CodeBlock, got {other:?}"),
        }
    }

    #[test]
    fn parses_long_single_line_rc_filter_display_math_as_single_block() {
        let formula = r"H(s) = \frac{1}{1 + sRC} = \frac{\omega_c}{s + \omega_c}, \quad H(j2\pi f) = \frac{1}{1 + j(f/f_c)}, \quad |H(f)| = \frac{1}{\sqrt{1 + (f/f_c)^2}}, \quad \angle H(f) = -\arctan(f/f_c), \quad h(t) = \omega_c e^{-\omega_c t} u(t)";
        let md_inline_delim = format!(
            "一阶 RC 低通滤波器的连续时间传递函数、幅频响应、相频响应及单位冲激响应分别为：\n\n$${formula}$$\n"
        );
        let doc_a = MarkdownDocument::parse(&md_inline_delim);
        assert_eq!(doc_a.blocks.len(), 2);
        assert!(matches!(&doc_a.blocks[1], Block::DisplayMath { latex, .. } if latex == formula));

        let md_fenced_delim = format!(
            "一阶 RC 低通滤波器的连续时间传递函数、幅频响应、相频响应及单位冲激响应分别为：\n\n$$\n{formula}\n$$\n"
        );
        let doc_b = MarkdownDocument::parse(&md_fenced_delim);
        assert_eq!(doc_b.blocks.len(), 2);
        assert!(matches!(&doc_b.blocks[1], Block::DisplayMath { latex, .. } if latex == formula));

        // Verify the LaTeX AST keeps the formula as one horizontal Row (never splits vertically).
        let ast = crate::latex::parse_latex(formula);
        assert!(matches!(ast, crate::latex::MathNode::Row(ref items) if items.len() > 10));
    }

    #[test]
    fn parses_cjk_strong_and_emphasis_across_punctuation_boundaries() {
        // Exact user-reported case: fullwidth closing parenthesis before `**` followed by CJK.
        let md = "用**预畸变双线性变换（Tustin 梯形离散）**构";
        let doc = MarkdownDocument::parse(md);
        assert_eq!(doc.blocks.len(), 1);
        match &doc.blocks[0] {
            Block::Paragraph { inlines, span, .. } => {
                assert_eq!(
                    inlines,
                    &vec![
                        Inline::Text("用".into()),
                        Inline::Strong(vec![Inline::Text(
                            "预畸变双线性变换（Tustin 梯形离散）".into()
                        )]),
                        Inline::Text("构".into()),
                    ]
                );
                assert_eq!(span.slice(md), Some(md));
            }
            other => panic!("expected Paragraph, got {other:?}"),
        }

        // Opening punctuation, quotes, ASCII punctuation, and CJK punctuation adjacent to Latin.
        let cases: &[(&str, Vec<Inline>)] = &[
            (
                "用**（Tustin）预畸变**构",
                vec![
                    Inline::Text("用".into()),
                    Inline::Strong(vec![Inline::Text("（Tustin）预畸变".into())]),
                    Inline::Text("构".into()),
                ],
            ),
            (
                "用**“重点”内容**构",
                vec![
                    Inline::Text("用".into()),
                    Inline::Strong(vec![Inline::Text("“重点”内容".into())]),
                    Inline::Text("构".into()),
                ],
            ),
            (
                "用**预畸变 (Tustin)**构",
                vec![
                    Inline::Text("用".into()),
                    Inline::Strong(vec![Inline::Text("预畸变 (Tustin)".into())]),
                    Inline::Text("构".into()),
                ],
            ),
            (
                "用**C++**构",
                vec![
                    Inline::Text("用".into()),
                    Inline::Strong(vec![Inline::Text("C++".into())]),
                    Inline::Text("构".into()),
                ],
            ),
            (
                "a**（中文）**b",
                vec![
                    Inline::Text("a".into()),
                    Inline::Strong(vec![Inline::Text("（中文）".into())]),
                    Inline::Text("b".into()),
                ],
            ),
            (
                "用**A（B）**构，再**C**看",
                vec![
                    Inline::Text("用".into()),
                    Inline::Strong(vec![Inline::Text("A（B）".into())]),
                    Inline::Text("构，再".into()),
                    Inline::Strong(vec![Inline::Text("C".into())]),
                    Inline::Text("看".into()),
                ],
            ),
            (
                "先**前面用**（说明）**后面构**完",
                vec![
                    Inline::Text("先".into()),
                    Inline::Strong(vec![Inline::Text("前面用".into())]),
                    Inline::Text("（说明）".into()),
                    Inline::Strong(vec![Inline::Text("后面构".into())]),
                    Inline::Text("完".into()),
                ],
            ),
            (
                "用*斜体（测试）*构",
                vec![
                    Inline::Text("用".into()),
                    Inline::Emphasis(vec![Inline::Text("斜体（测试）".into())]),
                    Inline::Text("构".into()),
                ],
            ),
            (
                "用***粗斜体（测试）***构",
                vec![
                    Inline::Text("用".into()),
                    Inline::Emphasis(vec![Inline::Strong(vec![Inline::Text(
                        "粗斜体（测试）".into(),
                    )])]),
                    Inline::Text("构".into()),
                ],
            ),
            (
                "用~~删除线（测试）~~构",
                vec![
                    Inline::Text("用".into()),
                    Inline::Strikethrough(vec![Inline::Text("删除线（测试）".into())]),
                    Inline::Text("构".into()),
                ],
            ),
        ];

        for (src, expected) in cases {
            let parsed = MarkdownDocument::parse(src);
            match &parsed.blocks[0] {
                Block::Paragraph { inlines, span, .. } => {
                    assert_eq!(inlines, expected, "mismatch for input: {src}");
                    assert_eq!(span.slice(src), Some(*src), "bad span for input: {src}");
                }
                other => panic!("expected Paragraph for `{src}`, got {other:?}"),
            }
        }
    }

    #[test]
    fn parses_cjk_strong_wrapping_code_math_links_highlights_and_html() {
        let code_doc = MarkdownDocument::parse("用**`code`**构");
        assert!(matches!(
            &code_doc.blocks[0],
            Block::Paragraph { inlines, .. }
                if inlines == &[
                    Inline::Text("用".into()),
                    Inline::Strong(vec![Inline::InlineCode("code".into())]),
                    Inline::Text("构".into()),
                ]
        ));

        let math_doc = MarkdownDocument::parse("用**$H(s)$**构");
        assert!(matches!(
            &math_doc.blocks[0],
            Block::Paragraph { inlines, .. }
                if inlines == &[
                    Inline::Text("用".into()),
                    Inline::Strong(vec![Inline::Math("H(s)".into())]),
                    Inline::Text("构".into()),
                ]
        ));

        let hl_doc = MarkdownDocument::parse("用**==高亮==**构");
        assert!(matches!(
            &hl_doc.blocks[0],
            Block::Paragraph { inlines, .. }
                if inlines == &[
                    Inline::Text("用".into()),
                    Inline::Strong(vec![Inline::Highlight(vec![Inline::Text("高亮".into())])]),
                    Inline::Text("构".into()),
                ]
        ));

        let kbd_doc = MarkdownDocument::parse("用**<kbd>Ctrl</kbd>**构");
        assert!(matches!(
            &kbd_doc.blocks[0],
            Block::Paragraph { inlines, .. }
                if inlines == &[
                    Inline::Text("用".into()),
                    Inline::Strong(vec![Inline::InlineCode("Ctrl".into())]),
                    Inline::Text("构".into()),
                ]
        ));

        let mark_doc = MarkdownDocument::parse("用**<mark>重点</mark>**构");
        assert!(matches!(
            &mark_doc.blocks[0],
            Block::Paragraph { inlines, .. }
                if inlines == &[
                    Inline::Text("用".into()),
                    Inline::Strong(vec![Inline::Highlight(vec![Inline::Text("重点".into())])]),
                    Inline::Text("构".into()),
                ]
        ));

        let link_doc = MarkdownDocument::parse("用**[链接](https://example.com/a)**构");
        assert!(matches!(
            &link_doc.blocks[0],
            Block::Paragraph { inlines, .. }
                if matches!(
                    inlines.as_slice(),
                    [
                        Inline::Text(a),
                        Inline::Strong(children),
                        Inline::Text(b)
                    ] if a == "用"
                        && b == "构"
                        && matches!(
                            children.as_slice(),
                            [Inline::Link { url, .. }] if url == "https://example.com/a"
                        )
                )
        ));
    }

    #[test]
    fn cjk_emphasis_preserves_escapes_code_math_ascii_and_exact_spans() {
        // Escaped asterisks remain literal.
        let esc = MarkdownDocument::parse(r"用\*\*预畸变（Tustin）\*\*构");
        assert!(matches!(
            &esc.blocks[0],
            Block::Paragraph { inlines, .. }
                if inlines == &[Inline::Text("用**预畸变（Tustin）**构".into())]
        ));

        // Inline code and fenced code blocks stay completely literal without leaked sentinels.
        let code_md =
            "行内 `用**预畸变（Tustin）**构`。\n\n```text\n用**预畸变（Tustin）**构\n```\n";
        let code_doc = MarkdownDocument::parse(code_md);
        assert!(matches!(
            &code_doc.blocks[0],
            Block::Paragraph { inlines, .. }
                if inlines.contains(&Inline::InlineCode("用**预畸变（Tustin）**构".into()))
        ));
        assert!(matches!(
            &code_doc.blocks[1],
            Block::CodeBlock { code, .. } if code == "用**预畸变（Tustin）**构\n"
        ));

        // Pure ASCII punctuation next to Latin preserves standard CommonMark behavior.
        let ascii_doc = MarkdownDocument::parse("a*(b+c)*d");
        assert!(matches!(
            &ascii_doc.blocks[0],
            Block::Paragraph { inlines, .. }
                if inlines == &[Inline::Text("a*(b+c)*d".into())]
        ));

        // Existing Unicode noncharacter `\u{FDD0}` in user text is preserved verbatim.
        let nonchar_md = "前缀\u{FDD0}用**预畸变（Tustin）**构";
        let nonchar_doc = MarkdownDocument::parse(nonchar_md);
        assert!(matches!(
            &nonchar_doc.blocks[0],
            Block::Paragraph { inlines, span, .. }
                if inlines == &[
                    Inline::Text("前缀\u{FDD0}用".into()),
                    Inline::Strong(vec![Inline::Text("预畸变（Tustin）".into())]),
                    Inline::Text("构".into()),
                ] && span.slice(nonchar_md) == Some(nonchar_md)
        ));

        // Exact spans across BOM + CRLF + table cells containing CJK strong spans.
        let table_md = "\u{feff}| 说明 |\r\n| --- |\r\n| 用**预畸变（Tustin）**构 |\r\n";
        let table_doc = MarkdownDocument::parse(table_md);
        match &table_doc.blocks[0] {
            Block::Table {
                rows, row_spans, ..
            } => {
                assert_eq!(
                    row_spans[0][0].slice(table_md),
                    Some("用**预畸变（Tustin）**构")
                );
                assert_eq!(
                    rows[0][0],
                    vec![
                        Inline::Text("用".into()),
                        Inline::Strong(vec![Inline::Text("预畸变（Tustin）".into())]),
                        Inline::Text("构".into()),
                    ]
                );
            }
            other => panic!("expected Table, got {other:?}"),
        }
    }
}
