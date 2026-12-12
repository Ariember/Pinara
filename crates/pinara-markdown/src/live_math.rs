//! Helpers for live Markdown inline editing of display and inline LaTeX math formulas.
//!
//! Pure string-analysis utilities with zero UI dependencies, used when a user clicks a rendered
//! Markdown block to edit its raw source inline while previewing math simultaneously.

/// Live math preview extracted from a Markdown block currently being edited inline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveMathPreview {
    /// Display math (`$$...$$` or fenced `math`/`latex`/`katex`), rendered centered in display style.
    Display(String),
    /// Inline math (`$...$`) containing the active caret inside a text block.
    Inline(String),
}

impl LiveMathPreview {
    pub fn latex(&self) -> &str {
        match self {
            Self::Display(s) | Self::Inline(s) => s.as_str(),
        }
    }

    pub fn is_display(&self) -> bool {
        matches!(self, Self::Display(_))
    }
}

/// Extracts a live math preview for the block currently being edited inline.
///
/// - When `block_source` contains a fenced `math`/`latex`/`katex` block or `$$...$$` display math,
///   returns [`LiveMathPreview::Display`] for the block containing (or nearest to) `cursor_byte`.
/// - When `prefer_display` is `true` (the user clicked a `Block::DisplayMath`), preserves display
///   preview mode even while the source is temporarily empty or has an incomplete leading `$`.
/// - Otherwise, if `cursor_byte` sits strictly inside an inline `$...$` span (`open < cursor <= close`),
///   returns [`LiveMathPreview::Inline`].
pub fn extract_live_math_preview(
    block_source: &str,
    cursor_byte: Option<usize>,
    prefer_display: bool,
) -> Option<LiveMathPreview> {
    let cursor = cursor_byte.map(|c| clamp_to_char_boundary(block_source, c));

    let fenced = scan_fenced_math_blocks(block_source);
    if !fenced.is_empty() {
        let chosen = pick_span_for_cursor(&fenced, cursor);
        return Some(LiveMathPreview::Display(chosen.latex.clone()));
    }

    let display_spans = scan_display_math_spans(block_source);
    if !display_spans.is_empty() {
        let chosen = pick_span_for_cursor(&display_spans, cursor);
        // Only show display preview for an unclosed `$$` when editing a math block or when the
        // caret is at/after the opening `$$`.
        if chosen.closed || prefer_display || cursor.is_some_and(|c| c >= chosen.start) {
            return Some(LiveMathPreview::Display(chosen.latex.clone()));
        }
    }

    if prefer_display {
        let trimmed = block_source.trim();
        if trimmed.is_empty() || trimmed == "$" {
            return Some(LiveMathPreview::Display(String::new()));
        }
    }

    if let Some(pos) = cursor {
        let inline_spans = scan_inline_math_spans(block_source);
        for span in inline_spans {
            if span.open_dollar < pos && pos <= span.close_dollar {
                return Some(LiveMathPreview::Inline(span.latex));
            }
        }
    }

    None
}

/// Finds a UTF-8 byte offset inside the `occurrence`-th inline `$...$` formula matching
/// `target_latex` (falling back to the first match if `occurrence` exceeds matches) so clicking a
/// rendered inline formula places the caret directly inside its source.
pub fn find_inline_math_cursor_offset(
    block_source: &str,
    target_latex: &str,
    occurrence: usize,
) -> Option<usize> {
    let needle = target_latex.trim();
    if needle.is_empty() {
        return None;
    }
    let matches: Vec<InlineMathMatch> = scan_inline_math_spans(block_source)
        .into_iter()
        .filter(|s| s.latex.trim() == needle)
        .collect();
    matches
        .get(occurrence)
        .or_else(|| matches.first())
        .map(|s| s.close_dollar)
}

/// Computes the initial UTF-8 byte cursor offset when opening a display math block for inline
/// editing (line 2 start for multi-line `$$\n...\n$$` / ```` ```math\n...\n``` ````, or right after
/// opening `$$` for single-line `$$...$$`).
pub fn display_math_initial_cursor_offset(block_source: &str) -> usize {
    let trimmed_leading = block_source.trim_start_matches([' ', '\t']);
    let lead_offset = block_source.len() - trimmed_leading.len();

    if trimmed_leading.starts_with("$$") {
        let after_open = lead_offset + 2;
        if let Some(nl_rel) = block_source[after_open..].find('\n') {
            let line2 = after_open + nl_rel + 1;
            if line2 <= block_source.len() {
                return line2;
            }
        }
        return after_open.min(block_source.len());
    }

    if (trimmed_leading.starts_with("```") || trimmed_leading.starts_with("~~~"))
        && let Some(nl_rel) = block_source[lead_offset..].find('\n')
    {
        let line2 = lead_offset + nl_rel + 1;
        if line2 <= block_source.len() {
            return line2;
        }
    }

    block_source.len()
}

struct DisplayMathMatch {
    start: usize,
    end: usize,
    closed: bool,
    latex: String,
}

struct InlineMathMatch {
    open_dollar: usize,
    close_dollar: usize,
    latex: String,
}

fn clamp_to_char_boundary(s: &str, idx: usize) -> usize {
    let mut pos = idx.min(s.len());
    while pos > 0 && !s.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

fn pick_span_for_cursor(spans: &[DisplayMathMatch], cursor: Option<usize>) -> &DisplayMathMatch {
    let Some(pos) = cursor else {
        return &spans[0];
    };
    if let Some(hit) = spans.iter().find(|s| pos >= s.start && pos <= s.end) {
        return hit;
    }
    spans
        .iter()
        .min_by_key(|s| {
            if pos < s.start {
                s.start - pos
            } else {
                pos.saturating_sub(s.end)
            }
        })
        .unwrap_or(&spans[0])
}

/// Strips optional leading blockquote markers (`> `) from a line for math extraction.
fn strip_quote_prefix(line: &str) -> &str {
    let mut rest = line;
    loop {
        let trimmed = rest.trim_start_matches([' ', '\t']);
        if let Some(after_gt) = trimmed.strip_prefix('>') {
            rest = after_gt.strip_prefix(' ').unwrap_or(after_gt);
        } else {
            return rest;
        }
    }
}

fn clean_math_inner(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for (idx, line) in raw.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let line_no_cr = line.trim_end_matches('\r');
        out.push_str(strip_quote_prefix(line_no_cr));
    }
    out.trim().to_string()
}

fn scan_fenced_math_blocks(source: &str) -> Vec<DisplayMathMatch> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut active: Option<(usize, char, usize, String)> = None;

    while pos <= source.len() {
        let rest = &source[pos..];
        let line_end_rel = rest.find('\n').unwrap_or(rest.len());
        let line = &rest[..line_end_rel];
        let line_no_cr = line.trim_end_matches('\r');
        let content = strip_quote_prefix(line_no_cr).trim_start();
        let next_pos = if line_end_rel < rest.len() {
            pos + line_end_rel + 1
        } else {
            source.len() + 1
        };

        if let Some((start_byte, fence_char, fence_len, mut body)) = active.take() {
            let close_count = content.chars().take_while(|&c| c == fence_char).count();
            let is_closing = close_count >= fence_len
                && content[close_count * fence_char.len_utf8()..]
                    .trim()
                    .is_empty();
            if is_closing {
                out.push(DisplayMathMatch {
                    start: start_byte,
                    end: pos + line_end_rel,
                    closed: true,
                    latex: body.trim().to_string(),
                });
            } else {
                if !body.is_empty() {
                    body.push('\n');
                }
                body.push_str(strip_quote_prefix(line_no_cr));
                active = Some((start_byte, fence_char, fence_len, body));
            }
        } else if content.starts_with("```") || content.starts_with("~~~") {
            let fence_char = content.chars().next().unwrap_or('`');
            let fence_len = content.chars().take_while(|&c| c == fence_char).count();
            let info = content[fence_len * fence_char.len_utf8()..]
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if matches!(info.as_str(), "math" | "latex" | "katex") {
                active = Some((pos, fence_char, fence_len, String::new()));
            }
        }

        if next_pos > source.len() {
            break;
        }
        pos = next_pos;
    }

    if let Some((start_byte, _, _, body)) = active {
        out.push(DisplayMathMatch {
            start: start_byte,
            end: source.len(),
            closed: false,
            latex: body.trim().to_string(),
        });
    }

    out
}

fn scan_display_math_spans(source: &str) -> Vec<DisplayMathMatch> {
    let bytes = source.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        // Skip backslash escapes.
        if bytes[i] == b'\\' {
            i = next_char_after_escape(source, i);
            continue;
        }
        // Skip inline code spans (`...`).
        if bytes[i] == b'`' {
            i = skip_backtick_span(source, i);
            continue;
        }
        if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'$' {
            let open_start = i;
            let inner_start = i + 2;
            let mut j = inner_start;
            let mut found_close = None;
            while j < bytes.len() {
                if bytes[j] == b'\\' {
                    j = next_char_after_escape(source, j);
                    continue;
                }
                if bytes[j] == b'$' && j + 1 < bytes.len() && bytes[j + 1] == b'$' {
                    found_close = Some(j);
                    break;
                }
                j += source[j..].chars().next().map(char::len_utf8).unwrap_or(1);
            }

            if let Some(close_start) = found_close {
                let inner = clean_math_inner(&source[inner_start..close_start]);
                out.push(DisplayMathMatch {
                    start: open_start,
                    end: close_start + 2,
                    closed: true,
                    latex: inner,
                });
                i = close_start + 2;
            } else {
                let inner = clean_math_inner(&source[inner_start..]);
                out.push(DisplayMathMatch {
                    start: open_start,
                    end: source.len(),
                    closed: false,
                    latex: inner,
                });
                break;
            }
            continue;
        }
        i += source[i..].chars().next().map(char::len_utf8).unwrap_or(1);
    }

    out
}

fn scan_inline_math_spans(source: &str) -> Vec<InlineMathMatch> {
    let bytes = source.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = next_char_after_escape(source, i);
            continue;
        }
        if bytes[i] == b'`' {
            i = skip_backtick_span(source, i);
            continue;
        }
        if bytes[i] == b'$' {
            // Skip `$$` (display math, handled separately).
            if i + 1 < bytes.len() && bytes[i + 1] == b'$' {
                i += 2;
                continue;
            }
            let open = i;
            let mut j = i + 1;
            let mut found_close = None;
            while j < bytes.len() {
                if bytes[j] == b'\\' {
                    j = next_char_after_escape(source, j);
                    continue;
                }
                // Inline math does not span blank lines.
                if bytes[j] == b'\n'
                    && (source[j + 1..].starts_with('\n') || source[j + 1..].starts_with("\r\n"))
                {
                    break;
                }
                if bytes[j] == b'$' {
                    // Reject `$$` as an inline closer.
                    if j + 1 < bytes.len() && bytes[j + 1] == b'$' {
                        break;
                    }
                    found_close = Some(j);
                    break;
                }
                j += source[j..].chars().next().map(char::len_utf8).unwrap_or(1);
            }

            if let Some(close) = found_close {
                let inner = clean_math_inner(&source[open + 1..close]);
                out.push(InlineMathMatch {
                    open_dollar: open,
                    close_dollar: close,
                    latex: inner,
                });
                i = close + 1;
                continue;
            }
        }
        i += source[i..].chars().next().map(char::len_utf8).unwrap_or(1);
    }

    out
}

fn next_char_after_escape(source: &str, backslash_idx: usize) -> usize {
    let after = backslash_idx + 1;
    if after >= source.len() {
        return source.len();
    }
    after
        + source[after..]
            .chars()
            .next()
            .map(char::len_utf8)
            .unwrap_or(1)
}

fn skip_backtick_span(source: &str, start: usize) -> usize {
    let bytes = source.as_bytes();
    let mut ticks = 0usize;
    while start + ticks < bytes.len() && bytes[start + ticks] == b'`' {
        ticks += 1;
    }
    let mut i = start + ticks;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let mut run = 0usize;
            while i + run < bytes.len() && bytes[i + run] == b'`' {
                run += 1;
            }
            if run == ticks {
                return i + run;
            }
            i += run;
            continue;
        }
        i += source[i..].chars().next().map(char::len_utf8).unwrap_or(1);
    }
    // Unclosed backtick run: skip only the opening backticks so later math still parses.
    start + ticks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_multiline_and_singleline_display_math() {
        let multi = "$$\np(01\\mid x_2)=P(1-P).\n$$";
        assert_eq!(
            extract_live_math_preview(multi, Some(3), true),
            Some(LiveMathPreview::Display("p(01\\mid x_2)=P(1-P).".into()))
        );
        assert_eq!(display_math_initial_cursor_offset(multi), 3);

        let single = "$$q(x_1) = \\frac{1}{2}$$";
        assert_eq!(
            extract_live_math_preview(single, Some(5), true),
            Some(LiveMathPreview::Display("q(x_1) = \\frac{1}{2}".into()))
        );
        assert_eq!(display_math_initial_cursor_offset(single), 2);
    }

    #[test]
    fn extracts_fenced_math_and_unclosed_blocks_while_typing() {
        let fenced = "```math\nE = mc^2\n```";
        assert_eq!(
            extract_live_math_preview(fenced, Some(8), true),
            Some(LiveMathPreview::Display("E = mc^2".into()))
        );
        assert_eq!(display_math_initial_cursor_offset(fenced), 8);

        let unclosed_dollars = "$$\n\\sum_{k=1}^{n} k";
        assert_eq!(
            extract_live_math_preview(unclosed_dollars, Some(unclosed_dollars.len()), true),
            Some(LiveMathPreview::Display("\\sum_{k=1}^{n} k".into()))
        );

        let unclosed_fence = "```latex\n\\alpha + \\beta";
        assert_eq!(
            extract_live_math_preview(unclosed_fence, Some(unclosed_fence.len()), true),
            Some(LiveMathPreview::Display("\\alpha + \\beta".into()))
        );

        let empty_display = "";
        assert_eq!(
            extract_live_math_preview(empty_display, Some(0), true),
            Some(LiveMathPreview::Display(String::new()))
        );
    }

    #[test]
    fn extracts_display_math_inside_callout_and_selects_active_span() {
        let callout = "> [!note] 推导\n> $$\n> p(x_1) = 1 - P\n> $$";
        assert_eq!(
            extract_live_math_preview(callout, Some(22), false),
            Some(LiveMathPreview::Display("p(x_1) = 1 - P".into()))
        );

        let two_blocks = "$$\na = 1\n$$\n\n$$\nb = 2\n$$";
        assert_eq!(
            extract_live_math_preview(two_blocks, Some(4), true),
            Some(LiveMathPreview::Display("a = 1".into()))
        );
        assert_eq!(
            extract_live_math_preview(two_blocks, Some(two_blocks.len() - 4), true),
            Some(LiveMathPreview::Display("b = 2".into()))
        );
    }

    #[test]
    fn extracts_inline_math_only_when_caret_is_inside_delimiters() {
        let para = "发送码字 $x_1 = 000$ 与 `$ignored$` 以及 $P$，价格 \\$10。";
        let x1_open = para.find("$x_1").unwrap();
        let x1_close = para[x1_open + 1..].find('$').unwrap() + x1_open + 1;

        // Before opening `$`: outside
        assert_eq!(extract_live_math_preview(para, Some(x1_open), false), None);
        // Right after opening `$`: inside
        assert_eq!(
            extract_live_math_preview(para, Some(x1_open + 1), false),
            Some(LiveMathPreview::Inline("x_1 = 000".into()))
        );
        // Right before closing `$`: inside
        assert_eq!(
            extract_live_math_preview(para, Some(x1_close), false),
            Some(LiveMathPreview::Inline("x_1 = 000".into()))
        );
        // Right after closing `$`: outside
        assert_eq!(
            extract_live_math_preview(para, Some(x1_close + 1), false),
            None
        );

        // Inside inline code backticks: ignored
        let ignored_pos = para.find("ignored").unwrap();
        assert_eq!(
            extract_live_math_preview(para, Some(ignored_pos), false),
            None
        );

        // Clicking rendered inline math locates its exact caret offset
        let offset = find_inline_math_cursor_offset(para, "x_1 = 000", 0).unwrap();
        assert_eq!(offset, x1_close);
        assert_eq!(
            extract_live_math_preview(para, Some(offset), false),
            Some(LiveMathPreview::Inline("x_1 = 000".into()))
        );

        // Duplicate inline formulas resolve the exact occurrence clicked
        let dup = "先出现 $x_1$，后面再次出现 $x_1$。";
        let first = find_inline_math_cursor_offset(dup, "x_1", 0).unwrap();
        let second = find_inline_math_cursor_offset(dup, "x_1", 1).unwrap();
        assert!(second > first);
        assert_eq!(&dup[first..first + 1], "$");
        assert_eq!(&dup[second..second + 1], "$");
        assert_eq!(find_inline_math_cursor_offset(dup, "x_1", 5), Some(first));
    }
}
