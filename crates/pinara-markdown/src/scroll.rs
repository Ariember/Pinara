//! Scroll controller and heading/block layout tracker for [`crate::MarkdownView`].
//!
//! Records each rendered heading's (and top-level block's) unscrolled vertical coordinate during
//! GPUI prepaint so a host application can:
//! - Jump directly to any outline heading or source line without leaving Preview mode.
//! - Track which heading is currently in view as the user scrolls.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::{Pixels, Point, ScrollHandle, point, px};

/// Breathing room left above a jumped-to heading inside the preview viewport.
const HEADING_SCROLL_TOP_MARGIN: f32 = 18.0;

/// Distance below the top edge of the viewport within which a heading counts as active.
const ACTIVE_HEADING_THRESHOLD: f32 = 64.0;

/// Pixel tolerance used to detect whether the user has manually scrolled away from a clicked target.
const PINNED_SCROLL_EPSILON: f32 = 2.0;

#[derive(Debug, Clone, Copy, Default)]
struct MeasuredAnchor {
    line: u32,
    unscrolled_top: f32,
    measured: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingScrollTarget {
    HeadingIndex(usize),
    Line(u32),
}

#[derive(Default)]
struct ScrollControllerInner {
    headings: Vec<MeasuredAnchor>,
    blocks: Vec<MeasuredAnchor>,
    pending: Option<PendingScrollTarget>,
    /// Keeps the clicked heading highlighted (e.g. near the bottom of a document where max scroll
    /// prevents the heading from reaching the top) until the user manually scrolls away.
    pinned_heading: Option<(usize, f32)>,
}

/// Shared scroll controller for [`crate::MarkdownView`].
#[derive(Clone, Default)]
pub struct MarkdownScrollController {
    handle: ScrollHandle,
    inner: Rc<RefCell<ScrollControllerInner>>,
}

impl MarkdownScrollController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn scroll_handle(&self) -> &ScrollHandle {
        &self.handle
    }

    /// Resets scroll offset to the top and drops cached measurements (call when switching notes).
    pub fn reset(&self) {
        self.handle.set_offset(Point::default());
        let mut inner = self.inner.borrow_mut();
        inner.headings.clear();
        inner.blocks.clear();
        inner.pending = None;
        inner.pinned_heading = None;
    }

    /// Scrolls the rendered Markdown preview to `heading_index` (0-based index into
    /// [`crate::MarkdownDocument::headings`]).
    ///
    /// Pass `defer_until_layout = true` if layout is about to change on this frame (for example,
    /// right after dismissing an inline block editor).
    pub fn scroll_to_heading(&self, heading_index: usize, defer_until_layout: bool) {
        let mut inner = self.inner.borrow_mut();
        if !defer_until_layout
            && let Some(target_y) = self.try_compute_heading_offset(&inner, heading_index)
        {
            self.handle.set_offset(point(px(0.0), px(target_y)));
            inner.pending = None;
            inner.pinned_heading = Some((heading_index, target_y));
            return;
        }
        let current_y: f32 = self.handle.offset().y.into();
        inner.pending = Some(PendingScrollTarget::HeadingIndex(heading_index));
        inner.pinned_heading = Some((heading_index, current_y));
    }

    /// Scrolls the rendered Markdown preview to the heading or block at `line_1based`.
    pub fn scroll_to_line(&self, line_1based: u32, defer_until_layout: bool) {
        let line = line_1based.max(1);
        let mut inner = self.inner.borrow_mut();
        if !defer_until_layout
            && let Some((target_y, matched_heading)) = self.try_compute_line_offset(&inner, line)
        {
            self.handle.set_offset(point(px(0.0), px(target_y)));
            inner.pending = None;
            inner.pinned_heading = matched_heading.map(|idx| (idx, target_y));
            return;
        }
        inner.pending = Some(PendingScrollTarget::Line(line));
        inner.pinned_heading = None;
    }

    /// Returns the 0-based index into [`crate::MarkdownDocument::headings`] that best represents
    /// the reader's current scroll position.
    pub fn active_heading_index(&self) -> Option<usize> {
        let mut inner = self.inner.borrow_mut();
        if inner.headings.is_empty() {
            return None;
        }

        let scroll_y: f32 = self.handle.offset().y.into();
        if let Some((pinned_idx, pinned_y)) = inner.pinned_heading {
            if pinned_idx < inner.headings.len()
                && (inner.pending.is_some() || (scroll_y - pinned_y).abs() <= PINNED_SCROLL_EPSILON)
            {
                return Some(pinned_idx);
            }
            inner.pinned_heading = None;
        }

        let viewport_bounds = self.handle.bounds();
        let viewport_h: f32 = viewport_bounds.size.height.into();
        if viewport_h <= 0.0 {
            return None;
        }
        let viewport_top: f32 = viewport_bounds.top().into();
        let measured: Vec<(usize, f32)> = inner
            .headings
            .iter()
            .enumerate()
            .filter(|(_, h)| h.measured)
            .map(|(idx, h)| (idx, h.unscrolled_top))
            .collect();

        compute_active_heading_index(viewport_top, scroll_y, &measured)
    }

    pub(crate) fn prepare_frame(&self, heading_count: usize, block_count: usize) {
        let mut inner = self.inner.borrow_mut();
        inner
            .headings
            .resize(heading_count, MeasuredAnchor::default());
        inner.blocks.resize(block_count, MeasuredAnchor::default());
    }

    pub(crate) fn record_heading(&self, index: usize, line: u32, unscrolled_top: Pixels) {
        let mut inner = self.inner.borrow_mut();
        if index >= inner.headings.len() {
            inner.headings.resize(index + 1, MeasuredAnchor::default());
        }
        inner.headings[index] = MeasuredAnchor {
            line,
            unscrolled_top: unscrolled_top.into(),
            measured: true,
        };
    }

    pub(crate) fn record_block(&self, index: usize, line: u32, unscrolled_top: Pixels) {
        let mut inner = self.inner.borrow_mut();
        if index >= inner.blocks.len() {
            inner.blocks.resize(index + 1, MeasuredAnchor::default());
        }
        inner.blocks[index] = MeasuredAnchor {
            line,
            unscrolled_top: unscrolled_top.into(),
            measured: true,
        };
    }

    /// Resolves any deferred scroll target now that headings and blocks have been prepainted.
    /// Returns `true` when the scroll offset was updated and the window should refresh.
    pub(crate) fn resolve_pending_after_prepaint(&self) -> bool {
        let mut inner = self.inner.borrow_mut();
        let Some(target) = inner.pending else {
            return false;
        };

        let resolved = match target {
            PendingScrollTarget::HeadingIndex(idx) => self
                .try_compute_heading_offset(&inner, idx)
                .map(|y| (y, Some(idx))),
            PendingScrollTarget::Line(line) => self.try_compute_line_offset(&inner, line),
        };

        if let Some((target_y, matched_heading)) = resolved {
            self.handle.set_offset(point(px(0.0), px(target_y)));
            inner.pending = None;
            inner.pinned_heading = matched_heading.map(|idx| (idx, target_y));
            true
        } else {
            // Drop unreachable targets once layout bounds are known so we never spin.
            let viewport_h: f32 = self.handle.bounds().size.height.into();
            if viewport_h > 0.0 {
                inner.pending = None;
            }
            false
        }
    }

    fn try_compute_heading_offset(
        &self,
        inner: &ScrollControllerInner,
        heading_index: usize,
    ) -> Option<f32> {
        let anchor = inner.headings.get(heading_index)?;
        if !anchor.measured {
            return None;
        }
        let bounds = self.handle.bounds();
        let viewport_h: f32 = bounds.size.height.into();
        if viewport_h <= 0.0 {
            return None;
        }
        let viewport_top: f32 = bounds.top().into();
        let max_scroll_y: f32 = self.handle.max_offset().y.into();
        Some(compute_scroll_offset_y(
            viewport_top,
            anchor.unscrolled_top,
            max_scroll_y,
        ))
    }

    fn try_compute_line_offset(
        &self,
        inner: &ScrollControllerInner,
        line_1based: u32,
    ) -> Option<(f32, Option<usize>)> {
        let bounds = self.handle.bounds();
        let viewport_h: f32 = bounds.size.height.into();
        if viewport_h <= 0.0 {
            return None;
        }
        let viewport_top: f32 = bounds.top().into();
        let max_scroll_y: f32 = self.handle.max_offset().y.into();

        if let Some((idx, anchor)) = inner
            .headings
            .iter()
            .enumerate()
            .find(|(_, h)| h.measured && h.line == line_1based)
        {
            let y = compute_scroll_offset_y(viewport_top, anchor.unscrolled_top, max_scroll_y);
            return Some((y, Some(idx)));
        }

        let block_anchor = inner
            .blocks
            .iter()
            .rfind(|b| b.measured && b.line <= line_1based)
            .or_else(|| inner.blocks.iter().find(|b| b.measured))?;
        let y = compute_scroll_offset_y(viewport_top, block_anchor.unscrolled_top, max_scroll_y);
        let active_heading = inner
            .headings
            .iter()
            .enumerate()
            .rev()
            .find(|(_, h)| h.measured && h.line <= line_1based)
            .map(|(idx, _)| idx);
        Some((y, active_heading))
    }
}

pub(crate) fn compute_scroll_offset_y(
    viewport_top: f32,
    target_unscrolled_top: f32,
    max_scroll_y: f32,
) -> f32 {
    let desired = viewport_top + HEADING_SCROLL_TOP_MARGIN - target_unscrolled_top;
    desired.clamp(-max_scroll_y.max(0.0), 0.0)
}

pub(crate) fn compute_active_heading_index(
    viewport_top: f32,
    scroll_offset_y: f32,
    measured_headings: &[(usize, f32)],
) -> Option<usize> {
    if measured_headings.is_empty() {
        return None;
    }
    let mut active = measured_headings[0].0;
    for &(idx, unscrolled_top) in measured_headings {
        let rel_top = (unscrolled_top + scroll_offset_y) - viewport_top;
        if rel_top <= ACTIVE_HEADING_THRESHOLD {
            active = idx;
        } else {
            break;
        }
    }
    Some(active)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_scroll_offset_clamps_top_and_bottom() {
        // Near the very top: clamps to 0.0 instead of overscrolling positive.
        assert_eq!(compute_scroll_offset_y(80.0, 90.0, 1000.0), 0.0);
        // Middle heading: lands at HEADING_SCROLL_TOP_MARGIN below viewport_top.
        assert_eq!(compute_scroll_offset_y(80.0, 500.0, 1000.0), -402.0);
        // Near bottom: clamps to -max_scroll_y.
        assert_eq!(compute_scroll_offset_y(80.0, 1800.0, 1000.0), -1000.0);
        // Non-scrollable short document: always 0.0.
        assert_eq!(compute_scroll_offset_y(80.0, 320.0, 0.0), 0.0);
    }

    #[test]
    fn active_heading_tracks_scroll_position_accurately() {
        let headings = vec![(0, 160.0), (1, 420.0), (2, 860.0), (3, 1400.0)];
        let viewport_top = 80.0;

        // At top of document (heading 0 is below threshold, e.g. under title/frontmatter):
        // falls back cleanly to the first heading.
        assert_eq!(
            compute_active_heading_index(viewport_top, 0.0, &headings),
            Some(0)
        );
        // Scrolled past heading 1:
        assert_eq!(
            compute_active_heading_index(viewport_top, -320.0, &headings),
            Some(1)
        );
        // Scrolled right to heading 2 (lands at 18px below viewport_top):
        assert_eq!(
            compute_active_heading_index(viewport_top, -762.0, &headings),
            Some(2)
        );
        // Scrolled deep into heading 3:
        assert_eq!(
            compute_active_heading_index(viewport_top, -1350.0, &headings),
            Some(3)
        );
    }

    #[test]
    fn active_heading_returns_none_when_empty() {
        assert_eq!(compute_active_heading_index(80.0, 0.0, &[]), None);
    }
}
