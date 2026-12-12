use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::diagnostics::char_display_width;
use crate::lsp::LspPositionEncoding;

/// 0-based LSP position (`line`, `character`) where `character` is counted in the negotiated
/// `LspPositionEncoding` (UTF-16 code units by default per LSP 3.17, or UTF-8 bytes / UTF-32 scalars).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct LspPosition {
    pub line: u32,
    pub character: u32,
}

impl LspPosition {
    pub const fn new(line: u32, character: u32) -> Self {
        Self { line, character }
    }
}

/// Half-open LSP range (`start..end`) in negotiated `LspPositionEncoding`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct LspRange {
    pub start: LspPosition,
    pub end: LspPosition,
}

impl LspRange {
    pub const fn new(start: LspPosition, end: LspPosition) -> Self {
        Self { start, end }
    }
}

/// 0-based editor position where `character` is a Unicode scalar (`char`) index on `line`,
/// matching `gpui_base::input::Position`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct EditorCharPosition {
    pub line: u32,
    pub character: u32,
}

impl EditorCharPosition {
    pub const fn new(line: u32, character: u32) -> Self {
        Self { line, character }
    }
}

/// 0-based visual display position (`line`, `column`) taking tab stops and East Asian / emoji
/// double-width glyphs into account.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct DisplayPosition {
    pub line: u32,
    pub column: u32,
}

impl DisplayPosition {
    pub const fn new(line: u32, column: u32) -> Self {
        Self { line, column }
    }
}

/// Byte-based incremental text edit on LF-normalized UTF-8 document text.
///
/// Mirrors `gpui_base::input::InputEdit` byte spans without coupling `pinara-core` to GPUI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextByteEdit {
    pub start_byte: usize,
    pub old_end_byte: usize,
    pub new_text: String,
}

impl TextByteEdit {
    pub fn new(start_byte: usize, old_end_byte: usize, new_text: impl Into<String>) -> Self {
        Self {
            start_byte,
            old_end_byte,
            new_text: new_text.into(),
        }
    }
}

/// Precomputed line-start byte index for fast O(log N) bidirectional conversion between:
/// - UTF-8 document byte offsets (Rope / `String`),
/// - `EditorCharPosition` (0-based Unicode `char` column matching `gpui-base::input::Position`),
/// - `LspPosition` (UTF-16 / UTF-8 / UTF-32 per negotiated `LspPositionEncoding`),
/// - `DisplayPosition` (visual column width with tabs, CJK, combining marks, and emoji).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineIndex {
    line_starts: Vec<usize>,
    text_len: usize,
}

impl LineIndex {
    pub fn new(text: &str) -> Self {
        let mut line_starts = vec![0usize];
        for (idx, byte) in text.bytes().enumerate() {
            if byte == b'\n' {
                line_starts.push(idx + 1);
            }
        }
        Self {
            line_starts,
            text_len: text.len(),
        }
    }

    /// Update the index for a validated edit in the current document's byte coordinates.
    pub(crate) fn apply_edit(&mut self, edit: &TextByteEdit) {
        // Each line start belongs to the LF immediately before it. Replacing [start, end)
        // therefore removes starts in (start, end], including a possible start at EOF.
        let first = self.line_starts.partition_point(|&p| p <= edit.start_byte);
        let after = self
            .line_starts
            .partition_point(|&p| p <= edit.old_end_byte);
        let removed = edit.old_end_byte - edit.start_byte;
        let added = edit.new_text.len();
        if added != removed {
            for pos in &mut self.line_starts[after..] {
                *pos = *pos - removed + added;
            }
            self.text_len = self.text_len - removed + added;
        }
        let inserted = edit
            .new_text
            .match_indices('\n')
            .map(|(i, _)| edit.start_byte + i + 1);
        self.line_starts.splice(first..after, inserted);
    }

    /// Total number of logical lines (at least 1 even for an empty document).
    pub fn line_count(&self) -> usize {
        self.line_starts.len()
    }

    /// Byte length of the indexed document.
    pub fn text_len(&self) -> usize {
        self.text_len
    }

    /// Returns the full byte range of `line` (including its trailing `\n` or `\r\n` if any).
    pub fn line_full_range(&self, line: u32) -> Range<usize> {
        let idx = line as usize;
        if idx >= self.line_starts.len() {
            return self.text_len..self.text_len;
        }
        let start = self.line_starts[idx];
        let end = self
            .line_starts
            .get(idx + 1)
            .copied()
            .unwrap_or(self.text_len);
        start..end
    }

    /// Returns the content byte range of `line`, excluding any trailing `\n` or `\r\n`.
    pub fn line_content_range(&self, text: &str, line: u32) -> Range<usize> {
        let full = self.line_full_range(line);
        let start = full.start.min(text.len());
        let mut end = full.end.min(text.len());
        let bytes = text.as_bytes();
        if end > start && bytes[end - 1] == b'\n' {
            end -= 1;
        }
        if end > start && bytes[end - 1] == b'\r' {
            end -= 1;
        }
        start..end
    }

    /// Converts a UTF-8 byte offset to `(line_0based, byte_offset_within_line_content)`.
    ///
    /// Out-of-bounds offsets clamp to EOF; offsets inside a multi-byte UTF-8 sequence snap
    /// backwards to a valid character boundary; offsets landing on `\r` right before `\n`
    /// snap to the end of line content.
    pub fn byte_offset_to_line_col_bytes(&self, text: &str, byte_offset: usize) -> (u32, usize) {
        let clamped = snap_to_char_boundary(text, byte_offset.min(text.len()));
        let line_idx = match self.line_starts.binary_search(&clamped) {
            Ok(exact) => exact,
            Err(insert_pos) => insert_pos.saturating_sub(1),
        };
        let line = line_idx as u32;
        let content = self.line_content_range(text, line);
        let col_bytes = clamped.saturating_sub(content.start).min(content.len());
        (line, col_bytes)
    }

    /// Converts a UTF-8 byte offset in `text` to an `LspPosition` under `encoding`.
    pub fn byte_offset_to_lsp_position(
        &self,
        text: &str,
        byte_offset: usize,
        encoding: LspPositionEncoding,
    ) -> LspPosition {
        let (line, col_bytes) = self.byte_offset_to_line_col_bytes(text, byte_offset);
        let content = self.line_content_range(text, line);
        let line_str = &text[content];
        let character = line_byte_offset_to_lsp_col(line_str, col_bytes, encoding);
        LspPosition::new(line, character)
    }

    /// Converts an `LspPosition` under `encoding` to a valid UTF-8 byte offset in `text`.
    ///
    /// Follows LSP 3.17 clamping semantics:
    /// - `pos.line >= line_count` clamps to EOF (`text.len()`);
    /// - `pos.character` beyond line content clamps to the end of line content;
    /// - A UTF-16 offset landing in the middle of a surrogate pair snaps cleanly to the start
    ///   of that Unicode scalar value rather than panicking.
    pub fn lsp_position_to_byte_offset(
        &self,
        text: &str,
        pos: LspPosition,
        encoding: LspPositionEncoding,
    ) -> usize {
        if (pos.line as usize) >= self.line_starts.len() {
            return text.len();
        }
        let content = self.line_content_range(text, pos.line);
        let line_str = &text[content.clone()];
        let col_bytes = line_lsp_col_to_byte_offset(line_str, pos.character, encoding);
        content.start + col_bytes
    }

    /// Converts a UTF-8 byte range to an `LspRange` (normalizing reversed ranges).
    pub fn byte_range_to_lsp_range(
        &self,
        text: &str,
        range: Range<usize>,
        encoding: LspPositionEncoding,
    ) -> LspRange {
        let (start_b, end_b) = if range.start <= range.end {
            (range.start, range.end)
        } else {
            (range.end, range.start)
        };
        let start = self.byte_offset_to_lsp_position(text, start_b, encoding);
        let end = if start_b == end_b {
            start
        } else {
            self.byte_offset_to_lsp_position(text, end_b, encoding)
        };
        LspRange::new(start, end)
    }

    /// Converts an `LspRange` to a valid UTF-8 byte range (normalizing reversed ranges).
    pub fn lsp_range_to_byte_range(
        &self,
        text: &str,
        range: LspRange,
        encoding: LspPositionEncoding,
    ) -> Range<usize> {
        let start = self.lsp_position_to_byte_offset(text, range.start, encoding);
        let end = self.lsp_position_to_byte_offset(text, range.end, encoding);
        if start <= end { start..end } else { end..start }
    }

    /// Converts a UTF-8 byte offset to a 0-based `EditorCharPosition` (`gpui-base::Position`).
    pub fn byte_offset_to_char_position(
        &self,
        text: &str,
        byte_offset: usize,
    ) -> EditorCharPosition {
        let (line, col_bytes) = self.byte_offset_to_line_col_bytes(text, byte_offset);
        let content = self.line_content_range(text, line);
        let line_str = &text[content];
        let safe_bytes = snap_to_char_boundary(line_str, col_bytes.min(line_str.len()));
        let ch_idx = line_str[..safe_bytes].chars().count();
        EditorCharPosition::new(line, ch_idx as u32)
    }

    /// Converts a 0-based `EditorCharPosition` (`gpui-base::Position`) to a UTF-8 byte offset.
    pub fn char_position_to_byte_offset(&self, text: &str, pos: EditorCharPosition) -> usize {
        if (pos.line as usize) >= self.line_starts.len() {
            return text.len();
        }
        let content = self.line_content_range(text, pos.line);
        let line_str = &text[content.clone()];
        let col_bytes = line_char_index_to_byte_offset(line_str, pos.character as usize);
        content.start + col_bytes
    }

    /// Converts an `LspPosition` directly to an `EditorCharPosition` (`gpui-base::Position`).
    pub fn lsp_position_to_char_position(
        &self,
        text: &str,
        pos: LspPosition,
        encoding: LspPositionEncoding,
    ) -> EditorCharPosition {
        if (pos.line as usize) >= self.line_starts.len() {
            return self.byte_offset_to_char_position(text, text.len());
        }
        let content = self.line_content_range(text, pos.line);
        let line_str = &text[content];
        let char_idx = line_lsp_col_to_char_index(line_str, pos.character, encoding);
        EditorCharPosition::new(pos.line, char_idx as u32)
    }

    /// Converts an `EditorCharPosition` (`gpui-base::Position`) directly to an `LspPosition`.
    pub fn char_position_to_lsp_position(
        &self,
        text: &str,
        pos: EditorCharPosition,
        encoding: LspPositionEncoding,
    ) -> LspPosition {
        if (pos.line as usize) >= self.line_starts.len() {
            return self.byte_offset_to_lsp_position(text, text.len(), encoding);
        }
        let content = self.line_content_range(text, pos.line);
        let line_str = &text[content];
        let lsp_col = line_char_index_to_lsp_col(line_str, pos.character as usize, encoding);
        LspPosition::new(pos.line, lsp_col)
    }

    /// Converts an `LspRange` to `(start, end)` `EditorCharPosition` bounds.
    pub fn lsp_range_to_char_range(
        &self,
        text: &str,
        range: LspRange,
        encoding: LspPositionEncoding,
    ) -> (EditorCharPosition, EditorCharPosition) {
        let start = self.lsp_position_to_char_position(text, range.start, encoding);
        let end = self.lsp_position_to_char_position(text, range.end, encoding);
        if start <= end {
            (start, end)
        } else {
            (end, start)
        }
    }

    /// Converts `(start, end)` `EditorCharPosition` bounds to an `LspRange`.
    pub fn char_range_to_lsp_range(
        &self,
        text: &str,
        start: EditorCharPosition,
        end: EditorCharPosition,
        encoding: LspPositionEncoding,
    ) -> LspRange {
        let (a, b) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        LspRange::new(
            self.char_position_to_lsp_position(text, a, encoding),
            self.char_position_to_lsp_position(text, b, encoding),
        )
    }

    /// Converts a UTF-8 byte offset to a visual `DisplayPosition` (tab-aware).
    pub fn byte_offset_to_display_position(
        &self,
        text: &str,
        byte_offset: usize,
        tab_size: usize,
    ) -> DisplayPosition {
        let (line, col_bytes) = self.byte_offset_to_line_col_bytes(text, byte_offset);
        let content = self.line_content_range(text, line);
        let line_str = &text[content];
        let col = line_byte_offset_to_display_col(line_str, col_bytes, tab_size);
        DisplayPosition::new(line, col)
    }

    /// Converts an `LspPosition` to a visual `DisplayPosition` (tab-aware).
    pub fn lsp_position_to_display_position(
        &self,
        text: &str,
        pos: LspPosition,
        encoding: LspPositionEncoding,
        tab_size: usize,
    ) -> DisplayPosition {
        let byte_offset = self.lsp_position_to_byte_offset(text, pos, encoding);
        self.byte_offset_to_display_position(text, byte_offset, tab_size)
    }

    /// Converts a visual `DisplayPosition` (tab-aware) to an `LspPosition`.
    pub fn display_position_to_lsp_position(
        &self,
        text: &str,
        pos: DisplayPosition,
        encoding: LspPositionEncoding,
        tab_size: usize,
    ) -> LspPosition {
        if (pos.line as usize) >= self.line_starts.len() {
            return self.byte_offset_to_lsp_position(text, text.len(), encoding);
        }
        let content = self.line_content_range(text, pos.line);
        let line_str = &text[content];
        let byte_col = line_display_col_to_byte_offset(line_str, pos.column, tab_size);
        let lsp_col = line_byte_offset_to_lsp_col(line_str, byte_col, encoding);
        LspPosition::new(pos.line, lsp_col)
    }
}

/// Strips a single trailing `\n` or `\r\n` from a single line slice so line-level helpers never
/// treat line terminators as character columns.
pub fn strip_line_terminator(line_text: &str) -> &str {
    let without_lf = line_text.strip_suffix('\n').unwrap_or(line_text);
    without_lf.strip_suffix('\r').unwrap_or(without_lf)
}

/// Snaps `byte_offset` down to the nearest valid UTF-8 character boundary within `text`.
pub fn snap_to_char_boundary(text: &str, byte_offset: usize) -> usize {
    let mut idx = byte_offset.min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

/// Converts a UTF-8 byte offset within a single line to an LSP column under `encoding`.
pub fn line_byte_offset_to_lsp_col(
    line_text: &str,
    byte_offset_in_line: usize,
    encoding: LspPositionEncoding,
) -> u32 {
    let line = strip_line_terminator(line_text);
    let safe_byte = snap_to_char_boundary(line, byte_offset_in_line.min(line.len()));
    let prefix = &line[..safe_byte];
    match encoding {
        LspPositionEncoding::Utf8 => prefix.len() as u32,
        LspPositionEncoding::Utf16 => prefix.chars().map(char::len_utf16).sum::<usize>() as u32,
        LspPositionEncoding::Utf32 => prefix.chars().count() as u32,
    }
}

/// Converts an LSP column within a single line under `encoding` to a valid UTF-8 byte offset.
pub fn line_lsp_col_to_byte_offset(
    line_text: &str,
    lsp_col: u32,
    encoding: LspPositionEncoding,
) -> usize {
    let line = strip_line_terminator(line_text);
    let target = lsp_col as usize;
    match encoding {
        LspPositionEncoding::Utf8 => snap_to_char_boundary(line, target.min(line.len())),
        LspPositionEncoding::Utf16 => {
            let mut utf16_acc = 0usize;
            for (byte_idx, ch) in line.char_indices() {
                if utf16_acc >= target {
                    return byte_idx;
                }
                let next = utf16_acc + ch.len_utf16();
                if next > target {
                    // Target landed on the trailing half of a surrogate pair; snap to char start.
                    return byte_idx;
                }
                utf16_acc = next;
            }
            line.len()
        }
        LspPositionEncoding::Utf32 => line_char_index_to_byte_offset(line, target),
    }
}

/// Converts a 0-based Unicode `char` index (`gpui-base::Position.character`) on a single line
/// to a UTF-8 byte offset.
pub fn line_char_index_to_byte_offset(line_text: &str, char_index: usize) -> usize {
    let line = strip_line_terminator(line_text);
    match line.char_indices().nth(char_index) {
        Some((byte_idx, _)) => byte_idx,
        None => line.len(),
    }
}

/// Converts a 0-based Unicode `char` index (`gpui-base::Position.character`) on a single line
/// to an LSP column under `encoding`.
pub fn line_char_index_to_lsp_col(
    line_text: &str,
    char_index: usize,
    encoding: LspPositionEncoding,
) -> u32 {
    let line = strip_line_terminator(line_text);
    let byte_offset = line_char_index_to_byte_offset(line, char_index);
    line_byte_offset_to_lsp_col(line, byte_offset, encoding)
}

/// Converts an LSP column on a single line under `encoding` to a 0-based Unicode `char` index
/// (`gpui-base::Position.character`).
pub fn line_lsp_col_to_char_index(
    line_text: &str,
    lsp_col: u32,
    encoding: LspPositionEncoding,
) -> usize {
    let line = strip_line_terminator(line_text);
    let byte_offset = line_lsp_col_to_byte_offset(line, lsp_col, encoding);
    line[..byte_offset].chars().count()
}

/// Converts a UTF-8 byte offset within a single line to a 0-based visual display column.
pub fn line_byte_offset_to_display_col(
    line_text: &str,
    byte_offset_in_line: usize,
    tab_size: usize,
) -> u32 {
    let line = strip_line_terminator(line_text);
    let safe_byte = snap_to_char_boundary(line, byte_offset_in_line.min(line.len()));
    let tab_stop = tab_size.max(1);
    let mut vis_col = 0usize;
    for ch in line[..safe_byte].chars() {
        if ch == '\t' {
            vis_col = ((vis_col / tab_stop) + 1) * tab_stop;
        } else {
            vis_col += char_display_width(ch);
        }
    }
    vis_col as u32
}

/// Converts a 0-based visual display column on a single line to a valid UTF-8 byte offset.
pub fn line_display_col_to_byte_offset(
    line_text: &str,
    display_col: u32,
    tab_size: usize,
) -> usize {
    let line = strip_line_terminator(line_text);
    let target = display_col as usize;
    let tab_stop = tab_size.max(1);
    let mut vis_col = 0usize;
    for (byte_idx, ch) in line.char_indices() {
        if vis_col >= target {
            return byte_idx;
        }
        let next = if ch == '\t' {
            ((vis_col / tab_stop) + 1) * tab_stop
        } else {
            vis_col + char_display_width(ch)
        };
        if next > target {
            return byte_idx;
        }
        vis_col = next;
    }
    line.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edited_line_index_matches_rebuilding_at_every_boundary() {
        let src = "头\r\n\n😀x\n";
        for start in (0..=src.len()).filter(|&i| src.is_char_boundary(i)) {
            for end in (start..=src.len()).filter(|&i| src.is_char_boundary(i)) {
                for replacement in ["", "a", "\n", "中\n\n", "🦊\r\ntail"] {
                    let mut index = LineIndex::new(src);
                    index.apply_edit(&TextByteEdit::new(start, end, replacement));
                    let mut edited = src.to_owned();
                    edited.replace_range(start..end, replacement);
                    assert_eq!(index, LineIndex::new(&edited));
                }
            }
        }
    }

    #[test]
    fn unicode_cjk_emoji_and_zwj_convert_accurately_across_utf8_utf16_utf32_and_display() {
        // Line 0: `/* 中文 😀 */ int x;`
        //   `/* `   -> 3B, 3 UTF-16, 3 chars, 3 display
        //   `中文`  -> 6B, 2 UTF-16, 2 chars, 4 display
        //   ` `     -> 1B, 1 UTF-16, 1 char,  1 display
        //   `😀`    -> 4B, 2 UTF-16, 1 char,  2 display
        //   ` */ `  -> 4B, 4 UTF-16, 4 chars, 4 display
        //   `int` starts at byte 18, UTF-16 col 12, char/UTF-32 col 11, display col 14.
        // Line 1: `\tconst char *s = "e\u{0301}👨‍👩‍👧‍👦";`
        let text = "/* 中文 😀 */ int x;\n\tconst char *s = \"e\u{0301}👨‍👩‍👧‍👦\";\n";
        let index = LineIndex::new(text);
        assert_eq!(index.line_count(), 3);

        let int_byte = text.find("int").expect("int token");
        assert_eq!(int_byte, 18);

        let pos_u16 = index.byte_offset_to_lsp_position(text, int_byte, LspPositionEncoding::Utf16);
        let pos_u8 = index.byte_offset_to_lsp_position(text, int_byte, LspPositionEncoding::Utf8);
        let pos_u32 = index.byte_offset_to_lsp_position(text, int_byte, LspPositionEncoding::Utf32);
        let pos_char = index.byte_offset_to_char_position(text, int_byte);
        let pos_disp = index.byte_offset_to_display_position(text, int_byte, 4);

        assert_eq!(pos_u16, LspPosition::new(0, 12));
        assert_eq!(pos_u8, LspPosition::new(0, 18));
        assert_eq!(pos_u32, LspPosition::new(0, 11));
        assert_eq!(pos_char, EditorCharPosition::new(0, 11));
        assert_eq!(pos_disp, DisplayPosition::new(0, 14));

        // Roundtrip back to exact byte offset in all three encodings.
        assert_eq!(
            index.lsp_position_to_byte_offset(text, pos_u16, LspPositionEncoding::Utf16),
            int_byte
        );
        assert_eq!(
            index.lsp_position_to_byte_offset(text, pos_u8, LspPositionEncoding::Utf8),
            int_byte
        );
        assert_eq!(
            index.lsp_position_to_byte_offset(text, pos_u32, LspPositionEncoding::Utf32),
            int_byte
        );
        assert_eq!(index.char_position_to_byte_offset(text, pos_char), int_byte);

        // Direct LSP <-> EditorCharPosition conversions (proving UTF-16 != char index).
        assert_eq!(
            index.lsp_position_to_char_position(text, pos_u16, LspPositionEncoding::Utf16),
            pos_char
        );
        assert_eq!(
            index.char_position_to_lsp_position(text, pos_char, LspPositionEncoding::Utf16),
            pos_u16
        );
        assert_eq!(
            index.display_position_to_lsp_position(text, pos_disp, LspPositionEncoding::Utf16, 4),
            pos_u16
        );

        // Line 1: check character immediately after ZWJ family emoji (`";`).
        let semi_byte = text.rfind(';').expect("semicolon");
        let quote_after_zwj = semi_byte - 1;
        for enc in [
            LspPositionEncoding::Utf16,
            LspPositionEncoding::Utf8,
            LspPositionEncoding::Utf32,
        ] {
            let lsp = index.byte_offset_to_lsp_position(text, quote_after_zwj, enc);
            assert_eq!(lsp.line, 1);
            assert_eq!(
                index.lsp_position_to_byte_offset(text, lsp, enc),
                quote_after_zwj
            );
            let ch_pos = index.lsp_position_to_char_position(text, lsp, enc);
            assert_eq!(index.char_position_to_lsp_position(text, ch_pos, enc), lsp);
        }

        // Display position after leading `\t` (tab_size = 4 vs 8).
        let const_byte = text.find("const").expect("const");
        assert_eq!(
            index.byte_offset_to_display_position(text, const_byte, 4),
            DisplayPosition::new(1, 4)
        );
        assert_eq!(
            index.byte_offset_to_display_position(text, const_byte, 8),
            DisplayPosition::new(1, 8)
        );
    }

    #[test]
    fn mid_surrogate_mid_utf8_clamping_and_crlf_boundaries_never_panic() {
        let text = "a😀b\r\n中文\r\n";
        let index = LineIndex::new(text);

        // `😀` occupies UTF-8 bytes 1..5 and UTF-16 units 1..3.
        // Mid-surrogate UTF-16 col 2 snaps cleanly to byte 1 (start of `😀`).
        assert_eq!(
            index.lsp_position_to_byte_offset(
                text,
                LspPosition::new(0, 2),
                LspPositionEncoding::Utf16
            ),
            1
        );
        // UTF-16 col 3 lands exactly on `b` (byte 5).
        assert_eq!(
            index.lsp_position_to_byte_offset(
                text,
                LspPosition::new(0, 3),
                LspPositionEncoding::Utf16
            ),
            5
        );
        // Mid-UTF-8 byte offset 3 snaps cleanly to byte 1.
        assert_eq!(
            index.lsp_position_to_byte_offset(
                text,
                LspPosition::new(0, 3),
                LspPositionEncoding::Utf8
            ),
            1
        );
        // Out-of-range column clamps to end of line content (before `\r\n`, byte 6).
        assert_eq!(
            index.lsp_position_to_byte_offset(
                text,
                LspPosition::new(0, 999),
                LspPositionEncoding::Utf16
            ),
            6
        );
        // Byte offset landing on `\r` (byte 6) or between `\r` and `\n` (byte 7) stays on line 0 end.
        assert_eq!(
            index.byte_offset_to_lsp_position(text, 7, LspPositionEncoding::Utf16),
            LspPosition::new(0, 4)
        );
        // Out-of-range line clamps to EOF.
        assert_eq!(
            index.lsp_position_to_byte_offset(
                text,
                LspPosition::new(99, 5),
                LspPositionEncoding::Utf16
            ),
            text.len()
        );

        // Empty document edge case.
        let empty = "";
        let empty_idx = LineIndex::new(empty);
        assert_eq!(
            empty_idx.byte_offset_to_lsp_position(empty, 0, LspPositionEncoding::Utf16),
            LspPosition::new(0, 0)
        );
        assert_eq!(
            empty_idx.lsp_position_to_byte_offset(
                empty,
                LspPosition::new(5, 5),
                LspPositionEncoding::Utf16
            ),
            0
        );
    }
}
