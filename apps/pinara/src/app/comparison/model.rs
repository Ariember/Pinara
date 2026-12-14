use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    time::{Duration, Instant},
};

use pinara_engine::process::CancelToken;
use similar::{DiffTag, DiffableStr, TextDiff};

pub(super) const MAX_BYTES: usize = 1024 * 1024;
const MAX_LINES: usize = 20_000;
const MAX_LINE_BYTES: usize = 16 * 1024;
const MAX_INLINE_PAIR_LINES: usize = 32;
const MAX_INLINE_LINE_BYTES: usize = 1024;
pub(super) const BUDGET: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    TooLarge,
    Timeout,
    Cancelled,
    Worker,
}

#[derive(Clone, Debug)]
pub(super) struct Hunk {
    pub old: Range<usize>,
    pub new: Range<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Row {
    pub old: Option<usize>,
    pub new: Option<usize>,
    pub hunk: Option<usize>,
    pub hidden: usize,
    pub section_start: usize,
}

pub(super) struct Difference {
    pub old: String,
    pub new: String,
    pub old_lines: Vec<Range<usize>>,
    pub new_lines: Vec<Range<usize>>,
    pub hunks: Vec<Hunk>,
    pub rows: Vec<Row>,
    pub side_rows: Vec<Row>,
    pub added_lines: usize,
    pub removed_lines: usize,
    /// Per-line changed UTF-8 byte ranges relative to that line's start in `old`.
    pub old_inline: HashMap<usize, Vec<Range<usize>>>,
    /// Per-line changed UTF-8 byte ranges relative to that line's start in `new`.
    pub new_inline: HashMap<usize, Vec<Range<usize>>>,
}

fn check(cancel: &CancelToken, deadline: Instant) -> Result<(), Failure> {
    if cancel.is_cancelled() {
        Err(Failure::Cancelled)
    } else if Instant::now() >= deadline {
        Err(Failure::Timeout)
    } else {
        Ok(())
    }
}

fn lines(text: &str) -> Result<Vec<Range<usize>>, Failure> {
    if text.len() > MAX_BYTES {
        return Err(Failure::TooLarge);
    }
    let mut offset = 0;
    let mut result = Vec::new();
    // Match similar's line tokenizer, including lone CR and a missing final newline.
    for line in text.tokenize_lines() {
        if line.len() > MAX_LINE_BYTES || result.len() >= MAX_LINES {
            return Err(Failure::TooLarge);
        }
        result.push(offset..offset + line.len());
        offset += line.len();
    }
    Ok(result)
}

pub(super) fn compute(
    old: String,
    new: String,
    cancel: &CancelToken,
) -> Result<Difference, Failure> {
    compute_until(old, new, cancel, Instant::now() + BUDGET)
}

pub(super) fn compute_until(
    old: String,
    new: String,
    cancel: &CancelToken,
    deadline: Instant,
) -> Result<Difference, Failure> {
    check(cancel, deadline)?;
    let old_lines = lines(&old)?;
    let new_lines = lines(&new)?;
    check(cancel, deadline)?;
    let diff = TextDiff::configure()
        .deadline(deadline)
        .diff_lines(&old, &new);
    // Similar may return a coarse approximation on timeout. Never offer it for restoration.
    check(cancel, deadline)?;
    let mut rows = Vec::new();
    let mut side_rows = Vec::new();
    let mut hunks = Vec::new();
    let mut added_lines = 0usize;
    let mut removed_lines = 0usize;
    let mut old_inline = HashMap::new();
    let mut new_inline = HashMap::new();
    for op in diff.ops() {
        check(cancel, deadline)?;
        let (tag, left, right) = op.as_tag_tuple();
        if tag == DiffTag::Equal {
            for (old, new) in left.zip(right) {
                let row = Row {
                    old: Some(old),
                    new: Some(new),
                    hunk: None,
                    hidden: 0,
                    section_start: 0,
                };
                side_rows.push(row.clone());
                rows.push(row);
            }
        } else {
            let hunk = hunks.len();
            removed_lines += left.len();
            added_lines += right.len();
            hunks.push(Hunk {
                old: byte_range(&old_lines, old.len(), left.clone()),
                new: byte_range(&new_lines, new.len(), right.clone()),
            });
            let pair_count = left.len().min(right.len());
            if pair_count > 0 && left.len().max(right.len()) <= MAX_INLINE_PAIR_LINES {
                for offset in 0..pair_count {
                    if Instant::now() >= deadline {
                        break;
                    }
                    let old_idx = left.start + offset;
                    let new_idx = right.start + offset;
                    let old_str = old[old_lines[old_idx].clone()].trim_end_matches(['\r', '\n']);
                    let new_str = new[new_lines[new_idx].clone()].trim_end_matches(['\r', '\n']);
                    if let Some((o_spans, n_spans)) = compute_intraline_spans(old_str, new_str) {
                        if !o_spans.is_empty() {
                            old_inline.insert(old_idx, o_spans);
                        }
                        if !n_spans.is_empty() {
                            new_inline.insert(new_idx, n_spans);
                        }
                    }
                }
            }
            for index in 0..left.len().max(right.len()) {
                side_rows.push(Row {
                    old: (index < left.len()).then_some(left.start + index),
                    new: (index < right.len()).then_some(right.start + index),
                    hunk: Some(hunk),
                    hidden: 0,
                    section_start: 0,
                });
            }
            for line in left {
                rows.push(Row {
                    old: Some(line),
                    new: None,
                    hunk: Some(hunk),
                    hidden: 0,
                    section_start: 0,
                });
            }
            for line in right {
                rows.push(Row {
                    old: None,
                    new: Some(line),
                    hunk: Some(hunk),
                    hidden: 0,
                    section_start: 0,
                });
            }
        }
    }
    check(cancel, deadline)?;
    Ok(Difference {
        old,
        new,
        old_lines,
        new_lines,
        hunks,
        rows,
        side_rows,
        added_lines,
        removed_lines,
        old_inline,
        new_inline,
    })
}

fn push_merged_span(out: &mut Vec<Range<usize>>, span: Range<usize>) {
    if span.start >= span.end {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.end == span.start
    {
        last.end = span.end;
        return;
    }
    out.push(span);
}

fn trim_common_affixes(old_sub: &str, new_sub: &str) -> (Range<usize>, Range<usize>, usize) {
    let mut prefix_bytes = 0usize;
    for (a, b) in old_sub.chars().zip(new_sub.chars()) {
        if a != b {
            break;
        }
        prefix_bytes += a.len_utf8();
    }
    let old_rem = &old_sub[prefix_bytes..];
    let new_rem = &new_sub[prefix_bytes..];
    let mut suffix_bytes = 0usize;
    for (a, b) in old_rem.chars().rev().zip(new_rem.chars().rev()) {
        if a != b {
            break;
        }
        suffix_bytes += a.len_utf8();
    }
    (
        prefix_bytes..(old_sub.len() - suffix_bytes),
        prefix_bytes..(new_sub.len() - suffix_bytes),
        prefix_bytes + suffix_bytes,
    )
}

pub(super) type InlineSpanPair = (Vec<Range<usize>>, Vec<Range<usize>>);

pub(super) fn compute_intraline_spans(old_line: &str, new_line: &str) -> Option<InlineSpanPair> {
    if old_line.is_empty()
        || new_line.is_empty()
        || old_line == new_line
        || old_line.len() > MAX_INLINE_LINE_BYTES
        || new_line.len() > MAX_INLINE_LINE_BYTES
    {
        return None;
    }
    let word_diff = TextDiff::from_words(old_line, new_line);
    let old_slices = word_diff.old_slices();
    let new_slices = word_diff.new_slices();

    let mut old_offsets = Vec::with_capacity(old_slices.len() + 1);
    let mut acc = 0usize;
    old_offsets.push(0);
    for s in old_slices {
        acc += s.len();
        old_offsets.push(acc);
    }

    let mut new_offsets = Vec::with_capacity(new_slices.len() + 1);
    acc = 0;
    new_offsets.push(0);
    for s in new_slices {
        acc += s.len();
        new_offsets.push(acc);
    }

    let mut equal_bytes = 0usize;
    let mut old_spans = Vec::new();
    let mut new_spans = Vec::new();

    for op in word_diff.ops() {
        let (tag, l, r) = op.as_tag_tuple();
        let ob = old_offsets[l.start]..old_offsets[l.end];
        let nb = new_offsets[r.start]..new_offsets[r.end];
        match tag {
            DiffTag::Equal => {
                equal_bytes += ob.len();
            }
            DiffTag::Delete => {
                push_merged_span(&mut old_spans, ob);
            }
            DiffTag::Insert => {
                push_merged_span(&mut new_spans, nb);
            }
            DiffTag::Replace => {
                let (o_trim, n_trim, shared) =
                    trim_common_affixes(&old_line[ob.clone()], &new_line[nb.clone()]);
                equal_bytes += shared;
                push_merged_span(
                    &mut old_spans,
                    (ob.start + o_trim.start)..(ob.start + o_trim.end),
                );
                push_merged_span(
                    &mut new_spans,
                    (nb.start + n_trim.start)..(nb.start + n_trim.end),
                );
            }
        }
    }

    let total_len = old_line.len() + new_line.len();
    if equal_bytes * 4 < total_len && equal_bytes < 6 {
        return None;
    }
    Some((old_spans, new_spans))
}

fn byte_range(lines: &[Range<usize>], len: usize, range: Range<usize>) -> Range<usize> {
    let start = lines.get(range.start).map_or(len, |line| line.start);
    let end = lines.get(range.end).map_or(len, |line| line.start);
    start..end
}

impl Difference {
    #[cfg(test)]
    pub fn visible_rows(&self, inline: bool, collapse: bool) -> Vec<Row> {
        self.visible_rows_with_expanded(inline, collapse, &HashSet::new())
    }

    pub fn visible_rows_with_expanded(
        &self,
        inline: bool,
        collapse: bool,
        expanded_sections: &HashSet<usize>,
    ) -> Vec<Row> {
        let rows = if inline { &self.rows } else { &self.side_rows };
        if !collapse {
            return rows.clone();
        }
        let mut result = Vec::new();
        let mut index = 0;
        while index < rows.len() {
            if rows[index].hunk.is_some() {
                result.push(rows[index].clone());
                index += 1;
                continue;
            }
            let start = index;
            while index < rows.len() && rows[index].hunk.is_none() {
                index += 1;
            }
            let count = index - start;
            if count <= 6 || expanded_sections.contains(&start) {
                result.extend_from_slice(&rows[start..index]);
            } else {
                result.extend_from_slice(&rows[start..start + 3]);
                result.push(Row {
                    old: None,
                    new: None,
                    hunk: None,
                    hidden: count - 6,
                    section_start: start,
                });
                result.extend_from_slice(&rows[index - 3..index]);
            }
        }
        result
    }
}

pub(super) fn step(selected: Option<usize>, count: usize, backwards: bool) -> Option<usize> {
    if count == 0 {
        return None;
    }
    Some(match selected.filter(|index| *index < count) {
        None if backwards => count - 1,
        None => 0,
        Some(0) if backwards => count - 1,
        Some(index) if backwards => index - 1,
        Some(index) => (index + 1) % count,
    })
}
