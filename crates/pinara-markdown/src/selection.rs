//! Native GPUI rendered-Markdown text selection controller for read-only Reading view.
//!
//! Coordinates mouse press/drag/double-click/triple-click selection, visual highlight geometry,
//! and plain-text clipboard extraction across all rendered blocks (`InlineFlowElement`, document
//! title, code blocks, tables, footnotes, display math) without ever flipping rendered blocks
//! back into raw Markdown source editors.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::{Pixels, Point};

/// Minimum pointer travel in logical pixels before a press turns into a text drag selection
/// (so plain clicks on links/wikilinks/tags still navigate cleanly).
const DRAG_THRESHOLD_PX: f32 = 3.0;

/// Character position within a rendered document frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SelectionPoint {
    /// 0-based index into the frame's top-to-bottom ordered selectable visual lines.
    pub line_idx: usize,
    /// UTF-8 char-boundary byte offset within that line's `plain_text`.
    pub byte_offset: usize,
}

/// Geometry of one painted segment on a visual line.
#[derive(Debug, Clone)]
pub enum SelectableSegmentKind {
    /// Character-accurate `(local_byte_offset, window_x_px)` stops covering `0..=local_len`.
    Shaped(Vec<(usize, f32)>),
    /// Atomic non-splittable run (e.g. inline or display LaTeX formula).
    Atomic,
}

/// One painted item inside a [`SelectableLine`].
#[derive(Debug, Clone)]
pub struct SelectableSegment {
    pub x_left: f32,
    pub x_right: f32,
    /// Byte range inside `SelectableLine::plain_text`.
    pub byte_start: usize,
    pub byte_end: usize,
    pub kind: SelectableSegmentKind,
}

/// One visual line registered during GPUI prepaint.
#[derive(Debug, Clone)]
pub struct SelectableLine {
    /// Stable grouping id for triple-click block selection (lines from the same rendered block
    /// share the same `block_id`).
    pub block_id: usize,
    /// Window-space vertical bounds.
    pub y_top: f32,
    pub y_bottom: f32,
    /// Concatenated plain text of all segments on this visual line.
    pub plain_text: String,
    /// Separator inserted after this line when joining multi-line selections (`""` for soft wrap,
    /// `"\n"` for block/hard line breaks, `"\t"` between sibling table cells).
    pub separator_after: &'static str,
    pub segments: Vec<SelectableSegment>,
}

impl SelectableLine {
    /// Resolves a window-space X coordinate to the closest UTF-8 byte offset on this line.
    pub fn byte_offset_for_x(&self, x: f32) -> usize {
        if self.segments.is_empty() || self.plain_text.is_empty() {
            return 0;
        }
        let first = &self.segments[0];
        if x <= first.x_left {
            return first.byte_start;
        }
        if let Some(last) = self.segments.last()
            && x >= last.x_right
        {
            return last.byte_end;
        }

        // Find the segment containing `x`, or the nearest boundary between adjacent segments.
        let mut best_seg_idx = 0usize;
        let mut best_dist = f32::INFINITY;
        for (idx, seg) in self.segments.iter().enumerate() {
            let dist = if x < seg.x_left {
                seg.x_left - x
            } else if x > seg.x_right {
                x - seg.x_right
            } else {
                0.0
            };
            if dist < best_dist {
                best_dist = dist;
                best_seg_idx = idx;
                if dist == 0.0 {
                    break;
                }
            }
        }

        let seg = &self.segments[best_seg_idx];
        match &seg.kind {
            SelectableSegmentKind::Atomic => {
                let mid = (seg.x_left + seg.x_right) * 0.5;
                if x < mid {
                    seg.byte_start
                } else {
                    seg.byte_end
                }
            }
            SelectableSegmentKind::Shaped(stops) => {
                if stops.is_empty() {
                    return seg.byte_start;
                }
                let mut best_local = 0usize;
                let mut best_dx = f32::INFINITY;
                for &(local_byte, stop_x) in stops {
                    let dx = (stop_x - x).abs();
                    if dx < best_dx {
                        best_dx = dx;
                        best_local = local_byte;
                    }
                }
                (seg.byte_start + best_local).min(seg.byte_end)
            }
        }
    }

    /// Resolves a UTF-8 byte offset on this line to a window-space X coordinate.
    pub fn x_for_byte_offset(&self, byte_offset: usize) -> f32 {
        if self.segments.is_empty() {
            return 0.0;
        }
        let clamped = byte_offset.min(self.plain_text.len());
        if clamped == 0 {
            return self.segments[0].x_left;
        }
        for seg in &self.segments {
            if clamped <= seg.byte_start {
                return seg.x_left;
            }
            if clamped <= seg.byte_end {
                let local = clamped - seg.byte_start;
                return match &seg.kind {
                    SelectableSegmentKind::Atomic => {
                        if local == 0 {
                            seg.x_left
                        } else {
                            seg.x_right
                        }
                    }
                    SelectableSegmentKind::Shaped(stops) => {
                        if let Some(&(_, sx)) = stops.iter().find(|&&(b, _)| b == local) {
                            sx
                        } else if local == 0 {
                            seg.x_left
                        } else {
                            seg.x_right
                        }
                    }
                };
            }
        }
        self.segments.last().map_or(0.0, |s| s.x_right)
    }

    /// Horizontal span `(left, right)` of this line's content, if non-empty.
    pub fn x_bounds(&self) -> Option<(f32, f32)> {
        let first = self.segments.first()?;
        let last = self.segments.last()?;
        Some((first.x_left, last.x_right))
    }
}

#[derive(Default)]
struct SelectionInner {
    lines: Vec<SelectableLine>,
    next_block_id: usize,
    anchor: Option<SelectionPoint>,
    head: Option<SelectionPoint>,
    dragging: bool,
    mouse_down_pos: Option<(f32, f32)>,
    did_drag: bool,
}

impl SelectionInner {
    fn ordered_range(&self) -> Option<(SelectionPoint, SelectionPoint)> {
        let a = self.anchor?;
        let b = self.head?;
        if a == b {
            return None;
        }
        Some(if a <= b { (a, b) } else { (b, a) })
    }

    fn clamp_point(&self, pt: SelectionPoint) -> Option<SelectionPoint> {
        if self.lines.is_empty() {
            return None;
        }
        let line_idx = pt.line_idx.min(self.lines.len() - 1);
        let line = &self.lines[line_idx];
        let mut byte = pt.byte_offset.min(line.plain_text.len());
        while byte > 0 && !line.plain_text.is_char_boundary(byte) {
            byte -= 1;
        }
        Some(SelectionPoint {
            line_idx,
            byte_offset: byte,
        })
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<SelectionPoint> {
        if self.lines.is_empty() {
            return None;
        }

        // Direct vertical hit first (handles multi-column table rows on the same Y band by picking
        // the horizontally matching cell!).
        let mut y_matches: Vec<usize> = self
            .lines
            .iter()
            .enumerate()
            .filter_map(|(idx, line)| (y >= line.y_top && y <= line.y_bottom).then_some(idx))
            .collect();

        if !y_matches.is_empty() {
            if y_matches.len() > 1 {
                y_matches.sort_by(|&a, &b| {
                    let da = horizontal_distance(&self.lines[a], x);
                    let db = horizontal_distance(&self.lines[b], x);
                    da.total_cmp(&db)
                });
            }
            let line_idx = y_matches[0];
            let byte_offset = self.lines[line_idx].byte_offset_for_x(x);
            return Some(SelectionPoint {
                line_idx,
                byte_offset,
            });
        }

        // Above the very first line -> start of document.
        let first_top = self
            .lines
            .iter()
            .map(|l| l.y_top)
            .fold(f32::INFINITY, f32::min);
        if y < first_top {
            return Some(SelectionPoint {
                line_idx: 0,
                byte_offset: 0,
            });
        }

        // Below the very last line -> end of document.
        let last_bottom = self
            .lines
            .iter()
            .map(|l| l.y_bottom)
            .fold(f32::NEG_INFINITY, f32::max);
        if y > last_bottom {
            let last_idx = self.lines.len() - 1;
            return Some(SelectionPoint {
                line_idx: last_idx,
                byte_offset: self.lines[last_idx].plain_text.len(),
            });
        }

        // Inside vertical gap between lines -> pick closest line by vertical (then horizontal) dist.
        let mut best_idx = 0usize;
        let mut best_score = (f32::INFINITY, f32::INFINITY);
        for (idx, line) in self.lines.iter().enumerate() {
            let dy = if y < line.y_top {
                line.y_top - y
            } else if y > line.y_bottom {
                y - line.y_bottom
            } else {
                0.0
            };
            let dx = horizontal_distance(line, x);
            let score = (dy, dx);
            if score.0 < best_score.0
                || ((score.0 - best_score.0).abs() < 0.5 && score.1 < best_score.1)
            {
                best_score = score;
                best_idx = idx;
            }
        }
        let byte_offset = self.lines[best_idx].byte_offset_for_x(x);
        Some(SelectionPoint {
            line_idx: best_idx,
            byte_offset,
        })
    }
}

fn horizontal_distance(line: &SelectableLine, x: f32) -> f32 {
    match line.x_bounds() {
        Some((left, right)) => {
            if x < left {
                left - x
            } else if x > right {
                x - right
            } else {
                0.0
            }
        }
        None => f32::INFINITY,
    }
}

/// Shared rendered-text selection controller for [`crate::MarkdownView`].
#[derive(Clone, Default)]
pub struct MarkdownSelectionController {
    inner: Rc<RefCell<SelectionInner>>,
}

impl MarkdownSelectionController {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears both active selection and recorded frame geometry (call when switching documents or
    /// leaving Reading view).
    pub fn clear(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.anchor = None;
        inner.head = None;
        inner.dragging = false;
        inner.mouse_down_pos = None;
        inner.did_drag = false;
    }

    /// Resets per-frame geometry at the start of a render pass while preserving the current
    /// `(line_idx, byte_offset)` selection across scrolling and repaints.
    pub(crate) fn begin_frame(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.lines.clear();
        inner.next_block_id = 0;
    }

    /// Allocates a fresh block grouping id for a rendered block element in the current frame.
    pub(crate) fn next_block_id(&self) -> usize {
        let mut inner = self.inner.borrow_mut();
        let id = inner.next_block_id;
        inner.next_block_id = inner.next_block_id.saturating_add(1);
        id
    }

    /// Registers one painted visual line during prepaint and returns its frame line index.
    pub(crate) fn push_line(&self, line: SelectableLine) -> usize {
        let mut inner = self.inner.borrow_mut();
        let idx = inner.lines.len();
        inner.lines.push(line);
        idx
    }

    /// Returns whether a non-empty text selection is currently active.
    pub fn has_selection(&self) -> bool {
        let inner = self.inner.borrow();
        let Some((start, end)) = inner.ordered_range() else {
            return false;
        };
        let Some(start) = inner.clamp_point(start) else {
            return false;
        };
        let Some(end) = inner.clamp_point(end) else {
            return false;
        };
        start < end
    }

    /// Returns true while the left mouse button is actively dragging a selection.
    pub fn is_dragging(&self) -> bool {
        self.inner.borrow().dragging
    }

    /// Returns true if the most recent press-move gesture crossed [`DRAG_THRESHOLD_PX`], so
    /// clickable links/tags can ignore mouse-up events that finished a drag selection.
    pub fn did_drag(&self) -> bool {
        self.inner.borrow().did_drag
    }

    /// Selects all rendered text currently laid out in the document.
    pub fn select_all(&self) {
        let mut inner = self.inner.borrow_mut();
        if inner.lines.is_empty() {
            inner.anchor = None;
            inner.head = None;
            return;
        }
        let last_idx = inner.lines.len() - 1;
        let last_len = inner.lines[last_idx].plain_text.len();
        inner.anchor = Some(SelectionPoint {
            line_idx: 0,
            byte_offset: 0,
        });
        inner.head = Some(SelectionPoint {
            line_idx: last_idx,
            byte_offset: last_len,
        });
        inner.dragging = false;
    }

    /// Handles left mouse press inside the Reading view viewport.
    pub fn on_mouse_down(&self, pos: Point<Pixels>, click_count: usize, shift_held: bool) {
        let x: f32 = pos.x.into();
        let y: f32 = pos.y.into();
        let mut inner = self.inner.borrow_mut();
        inner.mouse_down_pos = Some((x, y));
        inner.did_drag = false;

        let Some(hit) = inner.hit_test(x, y) else {
            inner.anchor = None;
            inner.head = None;
            inner.dragging = false;
            return;
        };

        if shift_held && inner.anchor.is_some() {
            inner.head = Some(hit);
            inner.dragging = true;
            return;
        }

        if click_count >= 3 {
            // Triple-click selects the entire rendered block containing `hit.line_idx`.
            let block_id = inner.lines[hit.line_idx].block_id;
            let mut start_line = hit.line_idx;
            while start_line > 0 && inner.lines[start_line - 1].block_id == block_id {
                start_line -= 1;
            }
            let mut end_line = hit.line_idx;
            while end_line + 1 < inner.lines.len() && inner.lines[end_line + 1].block_id == block_id
            {
                end_line += 1;
            }
            let end_len = inner.lines[end_line].plain_text.len();
            inner.anchor = Some(SelectionPoint {
                line_idx: start_line,
                byte_offset: 0,
            });
            inner.head = Some(SelectionPoint {
                line_idx: end_line,
                byte_offset: end_len,
            });
            inner.dragging = false;
            inner.did_drag = true;
            return;
        }

        if click_count == 2 {
            // Double-click selects the word / CJK token under the pointer.
            let text = &inner.lines[hit.line_idx].plain_text;
            let (word_start, word_end) = word_bounds_at(text, hit.byte_offset);
            inner.anchor = Some(SelectionPoint {
                line_idx: hit.line_idx,
                byte_offset: word_start,
            });
            inner.head = Some(SelectionPoint {
                line_idx: hit.line_idx,
                byte_offset: word_end,
            });
            inner.dragging = false;
            inner.did_drag = word_start < word_end;
            return;
        }

        inner.anchor = Some(hit);
        inner.head = Some(hit);
        inner.dragging = true;
    }

    /// Updates the active drag selection as the pointer moves. Returns `true` when the selection
    /// changed and a repaint is warranted.
    pub fn on_mouse_move(&self, pos: Point<Pixels>) -> bool {
        let x: f32 = pos.x.into();
        let y: f32 = pos.y.into();
        let mut inner = self.inner.borrow_mut();
        if !inner.dragging {
            return false;
        }
        if let Some((dx0, dy0)) = inner.mouse_down_pos
            && ((x - dx0).hypot(y - dy0) >= DRAG_THRESHOLD_PX)
        {
            inner.did_drag = true;
        }
        let Some(hit) = inner.hit_test(x, y) else {
            return false;
        };
        if inner.head == Some(hit) {
            return false;
        }
        inner.head = Some(hit);
        true
    }

    /// Finishes an active drag selection on left mouse release.
    pub fn on_mouse_up(&self, pos: Point<Pixels>) {
        let x: f32 = pos.x.into();
        let y: f32 = pos.y.into();
        let mut inner = self.inner.borrow_mut();
        if !inner.dragging {
            return;
        }
        if let Some((dx0, dy0)) = inner.mouse_down_pos
            && ((x - dx0).hypot(y - dy0) >= DRAG_THRESHOLD_PX)
        {
            inner.did_drag = true;
        }
        if inner.did_drag
            && let Some(hit) = inner.hit_test(x, y)
        {
            inner.head = Some(hit);
        }
        inner.dragging = false;
        if inner.anchor == inner.head {
            inner.anchor = None;
            inner.head = None;
        }
    }

    /// Returns the window-space horizontal highlight span `(x_left, x_right)` for `line_idx` if
    /// any portion of that line is currently selected.
    pub(crate) fn highlight_x_range(&self, line_idx: usize) -> Option<(f32, f32)> {
        let inner = self.inner.borrow();
        let (raw_start, raw_end) = inner.ordered_range()?;
        let start = inner.clamp_point(raw_start)?;
        let end = inner.clamp_point(raw_end)?;
        if start >= end || line_idx < start.line_idx || line_idx > end.line_idx {
            return None;
        }
        let line = inner.lines.get(line_idx)?;
        if line.segments.is_empty() {
            return None;
        }
        let b_start = if line_idx == start.line_idx {
            start.byte_offset
        } else {
            0
        };
        let b_end = if line_idx == end.line_idx {
            end.byte_offset
        } else {
            line.plain_text.len()
        };
        if b_start >= b_end {
            // If this line is strictly between start and end (e.g. an empty code line), highlight a
            // tiny sliver so multi-line selection continuity stays visible.
            if line_idx > start.line_idx && line_idx < end.line_idx {
                let x = line.segments[0].x_left;
                return Some((x, x + 6.0));
            }
            return None;
        }
        let x1 = line.x_for_byte_offset(b_start);
        let x2 = line.x_for_byte_offset(b_end);
        if x2 > x1 { Some((x1, x2)) } else { None }
    }

    /// Extracts the plain text of the current selection for clipboard copying.
    pub fn selected_text(&self) -> Option<String> {
        let inner = self.inner.borrow();
        let (raw_start, raw_end) = inner.ordered_range()?;
        let start = inner.clamp_point(raw_start)?;
        let end = inner.clamp_point(raw_end)?;
        if start >= end {
            return None;
        }

        let mut out = String::new();
        for (idx, line) in inner
            .lines
            .iter()
            .enumerate()
            .take(end.line_idx + 1)
            .skip(start.line_idx)
        {
            let b_start = if idx == start.line_idx {
                start.byte_offset
            } else {
                0
            };
            let b_end = if idx == end.line_idx {
                end.byte_offset
            } else {
                line.plain_text.len()
            };
            if b_start <= b_end && b_end <= line.plain_text.len() {
                out.push_str(&line.plain_text[b_start..b_end]);
            }
            if idx < end.line_idx {
                out.push_str(line.separator_after);
            }
        }
        (!out.is_empty()).then_some(out)
    }

    /// Extracts all rendered plain text in the current frame (useful for "Copy all").
    pub fn all_plain_text(&self) -> Option<String> {
        let inner = self.inner.borrow();
        if inner.lines.is_empty() {
            return None;
        }
        let mut out = String::new();
        let last = inner.lines.len() - 1;
        for (idx, line) in inner.lines.iter().enumerate() {
            out.push_str(&line.plain_text);
            if idx < last {
                out.push_str(line.separator_after);
            }
        }
        (!out.is_empty()).then_some(out)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Whitespace,
    AsciiWord,
    Cjk,
    Punctuation,
}

fn classify_char(c: char) -> CharClass {
    if c.is_whitespace() {
        CharClass::Whitespace
    } else if c.is_ascii_alphanumeric() || c == '_' {
        CharClass::AsciiWord
    } else if is_cjk_char(c) {
        CharClass::Cjk
    } else {
        CharClass::Punctuation
    }
}

fn is_cjk_char(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x3040..=0x30FF
            | 0xAC00..=0xD7AF
    )
}

/// Computes UTF-8 `(start, end)` byte boundaries of the word/token around `byte_offset`.
fn word_bounds_at(text: &str, byte_offset: usize) -> (usize, usize) {
    if text.is_empty() {
        return (0, 0);
    }
    let mut chars: Vec<(usize, char)> = text.char_indices().collect();
    if chars.is_empty() {
        return (0, 0);
    }
    let target_idx = chars
        .iter()
        .position(|(b, c)| byte_offset >= *b && byte_offset < *b + c.len_utf8())
        .unwrap_or_else(|| {
            if byte_offset >= text.len() {
                chars.len() - 1
            } else {
                0
            }
        });
    let cls = classify_char(chars[target_idx].1);
    let mut start_i = target_idx;
    while start_i > 0 && classify_char(chars[start_i - 1].1) == cls {
        start_i -= 1;
    }
    let mut end_i = target_idx;
    while end_i + 1 < chars.len() && classify_char(chars[end_i + 1].1) == cls {
        end_i += 1;
    }
    let start_b = chars[start_i].0;
    let end_b = chars[end_i].0 + chars[end_i].1.len_utf8();
    // Silence unused mut warning if compiler ever narrows `chars`.
    let _ = &mut chars;
    (start_b, end_b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{point, px};

    fn make_ascii_line(
        block_id: usize,
        y_top: f32,
        y_bottom: f32,
        text: &str,
        sep: &'static str,
    ) -> SelectableLine {
        let mut stops = Vec::new();
        let mut x = 10.0f32;
        for (b, ch) in text.char_indices() {
            stops.push((b, x));
            x += if ch.is_ascii() { 10.0 } else { 18.0 };
        }
        stops.push((text.len(), x));
        SelectableLine {
            block_id,
            y_top,
            y_bottom,
            plain_text: text.to_string(),
            separator_after: sep,
            segments: vec![SelectableSegment {
                x_left: 10.0,
                x_right: x,
                byte_start: 0,
                byte_end: text.len(),
                kind: SelectableSegmentKind::Shaped(stops),
            }],
        }
    }

    #[test]
    fn drag_selection_extracts_cjk_and_joins_soft_wrap_vs_blocks() {
        let ctrl = MarkdownSelectionController::new();
        ctrl.begin_frame();
        let b0 = ctrl.next_block_id();
        ctrl.push_line(make_ascii_line(b0, 0.0, 20.0, "你好世界", ""));
        ctrl.push_line(make_ascii_line(b0, 20.0, 40.0, "继续阅读", "\n"));
        let b1 = ctrl.next_block_id();
        ctrl.push_line(make_ascii_line(b1, 50.0, 70.0, "Hello Rust", "\n"));

        // Press after "你好" (x = 10 + 36 = 46) on line 0, drag into "Hello" on line 2 (x = 10 + 50 = 60).
        ctrl.on_mouse_down(point(px(46.0), px(10.0)), 1, false);
        assert!(!ctrl.did_drag());
        assert!(ctrl.on_mouse_move(point(px(60.0), px(60.0))));
        assert!(ctrl.did_drag());
        ctrl.on_mouse_up(point(px(60.0), px(60.0)));

        assert_eq!(ctrl.selected_text().as_deref(), Some("世界继续阅读\nHello"));
        assert!(ctrl.highlight_x_range(0).is_some());
        assert!(ctrl.highlight_x_range(1).is_some());
        assert!(ctrl.highlight_x_range(2).is_some());
    }

    #[test]
    fn plain_click_does_not_mark_did_drag_and_clears_selection() {
        let ctrl = MarkdownSelectionController::new();
        ctrl.begin_frame();
        let b0 = ctrl.next_block_id();
        ctrl.push_line(make_ascii_line(b0, 0.0, 20.0, "Click link", "\n"));

        ctrl.on_mouse_down(point(px(25.0), px(10.0)), 1, false);
        ctrl.on_mouse_up(point(px(26.0), px(10.0)));

        assert!(!ctrl.did_drag());
        assert!(!ctrl.has_selection());
        assert_eq!(ctrl.selected_text(), None);
    }

    #[test]
    fn double_and_triple_click_select_word_and_block() {
        let ctrl = MarkdownSelectionController::new();
        ctrl.begin_frame();
        let b0 = ctrl.next_block_id();
        ctrl.push_line(make_ascii_line(b0, 0.0, 20.0, "hello world", ""));
        ctrl.push_line(make_ascii_line(b0, 20.0, 40.0, " second line", "\n"));

        // Double-click inside "world" (starts at x=70)
        ctrl.on_mouse_down(point(px(85.0), px(10.0)), 2, false);
        assert_eq!(ctrl.selected_text().as_deref(), Some("world"));

        // Triple-click selects whole block across both soft-wrapped lines
        ctrl.on_mouse_down(point(px(85.0), px(10.0)), 3, false);
        assert_eq!(
            ctrl.selected_text().as_deref(),
            Some("hello world second line")
        );

        // Select all works even with multiple blocks
        let b1 = ctrl.next_block_id();
        ctrl.push_line(make_ascii_line(b1, 50.0, 70.0, "next", "\n"));
        ctrl.select_all();
        assert_eq!(
            ctrl.selected_text().as_deref(),
            Some("hello world second line\nnext")
        );
    }
}
