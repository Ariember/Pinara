use std::{
    ops::Range,
    time::{Duration, Instant},
};

use pinara_engine::process::CancelToken;
use similar::{DiffTag, DiffableStr, TextDiff};

pub(super) const MAX_BYTES: usize = 1024 * 1024;
const MAX_LINES: usize = 20_000;
const MAX_LINE_BYTES: usize = 16 * 1024;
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
}

pub(super) struct Difference {
    pub old: String,
    pub new: String,
    pub old_lines: Vec<Range<usize>>,
    pub new_lines: Vec<Range<usize>>,
    pub hunks: Vec<Hunk>,
    pub rows: Vec<Row>,
    pub side_rows: Vec<Row>,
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
                };
                side_rows.push(row.clone());
                rows.push(row);
            }
        } else {
            let hunk = hunks.len();
            hunks.push(Hunk {
                old: byte_range(&old_lines, old.len(), left.clone()),
                new: byte_range(&new_lines, new.len(), right.clone()),
            });
            for index in 0..left.len().max(right.len()) {
                side_rows.push(Row {
                    old: (index < left.len()).then_some(left.start + index),
                    new: (index < right.len()).then_some(right.start + index),
                    hunk: Some(hunk),
                    hidden: 0,
                });
            }
            for line in left {
                rows.push(Row {
                    old: Some(line),
                    new: None,
                    hunk: Some(hunk),
                    hidden: 0,
                });
            }
            for line in right {
                rows.push(Row {
                    old: None,
                    new: Some(line),
                    hunk: Some(hunk),
                    hidden: 0,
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
    })
}

fn byte_range(lines: &[Range<usize>], len: usize, range: Range<usize>) -> Range<usize> {
    let start = lines.get(range.start).map_or(len, |line| line.start);
    let end = lines.get(range.end).map_or(len, |line| line.start);
    start..end
}

impl Difference {
    pub fn visible_rows(&self, inline: bool, collapse: bool) -> Vec<Row> {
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
            if count <= 6 {
                result.extend_from_slice(&rows[start..index]);
            } else {
                result.extend_from_slice(&rows[start..start + 3]);
                result.push(Row {
                    old: None,
                    new: None,
                    hunk: None,
                    hidden: count - 6,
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
