use std::ops::Range;

use gpui_kit::base::input::{Rope, RopeExt as _};

// Bound indexing and preview work even for a single enormous line or dense matches.
pub(super) const MAX_LINES: usize = 2_000;
const PREVIEW_BYTES: usize = 1_024;

#[derive(Default)]
pub(crate) struct MatchingLines {
    pub open: bool,
    pub rows: Vec<MatchingLine>,
    pub truncated: bool,
}

pub(crate) struct MatchingLine {
    pub line: usize,
    pub first_match: usize,
}

impl MatchingLines {
    pub fn refresh(&mut self, source: &Rope, matches: &[Range<usize>]) {
        self.rows.clear();
        self.truncated = false;
        if !self.open {
            return;
        }
        let mut index = 0;
        let mut next_line = 0;
        while let Some(matched) = matches.get(index) {
            if self.rows.len() == MAX_LINES {
                self.truncated = true;
                break;
            }
            let line = source.offset_to_point(matched.start).row.max(next_line);
            self.rows.push(MatchingLine {
                line,
                first_match: index,
            });
            next_line = line + 1;
            if next_line >= source.lines_len() {
                break;
            }
            let end = source.line_start_offset(next_line);
            index = matches.partition_point(|range| range.end <= end && range.start < end);
        }
    }
}

impl MatchingLine {
    pub fn preview(&self, source: &Rope, matches: &[Range<usize>]) -> (String, Vec<Range<usize>>) {
        let line_start = source.line_start_offset(self.line);
        let line_end = source.line_end_offset(self.line);
        let anchor = matches[self.first_match].start.max(line_start);
        let start = source
            .char_to_byte_idx(source.byte_to_char_idx(anchor.saturating_sub(80).max(line_start)));
        let end =
            source.char_to_byte_idx(source.byte_to_char_idx((start + PREVIEW_BYTES).min(line_end)));
        let mut text = source.slice(start..end).to_string();
        text.truncate(text.trim_end_matches(['\r', '\n']).len());
        let end = start + text.len();
        let first = matches.partition_point(|range| range.end < start);
        let highlights = matches[first..]
            .iter()
            .take_while(|range| range.start <= end)
            .filter_map(|range| {
                let from = range.start.max(start) - start;
                let to = range.end.min(end) - start;
                (from < to).then_some(from..to)
            })
            .collect();
        (text, highlights)
    }
}
