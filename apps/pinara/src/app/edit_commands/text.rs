mod lines;
mod transforms;

use std::ops::Range;

use gpui_kit::base::input::{Rope, RopeExt as _};
use pinara_core::tr;

use super::EditCommand;

pub(super) type Selections = Vec<(Range<usize>, bool)>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Edit {
    pub range: Range<usize>,
    pub replacement: String,
}

impl Edit {
    pub fn new(range: Range<usize>, replacement: impl Into<String>) -> Self {
        Self {
            range,
            replacement: replacement.into(),
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct EditPlan {
    pub edits: Vec<Edit>,
    pub selections: Option<Selections>,
    pub clipboard: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EditError {
    Json,
    Unicode,
    Comment,
    NestedComment,
    Overlap,
}

impl EditError {
    pub fn message(self) -> String {
        match self {
            Self::Json => tr!("editor.commands.invalid_json"),
            Self::Unicode => tr!("editor.commands.invalid_unicode"),
            Self::Comment => tr!("editor.commands.unsupported_comment"),
            Self::NestedComment => tr!("editor.commands.nested_comment"),
            Self::Overlap => tr!("editor.commands.overlap"),
        }
        .to_string()
    }
}

pub(super) fn plan(
    command: EditCommand,
    source: &str,
    selections: &Selections,
    language: &str,
    tab_width: usize,
) -> Result<EditPlan, EditError> {
    use EditCommand::*;
    let mut result = match command {
        MoveLinesUp
        | MoveLinesDown
        | CopyLinesUp
        | CopyLinesDown
        | DeleteLine
        | InsertLineAbove
        | InsertLineBelow
        | JoinLines
        | SortLinesAscending
        | SortLinesDescending
        | TrimTrailingWhitespace
        | IndentationToSpaces
        | IndentationToTabs
        | ToggleLineComment => lines::plan(command, source, selections, language, tab_width)?,
        ToggleBlockComment => block_comment(source, selections, language)?,
        Uppercase | Lowercase | Titlecase | DecodeUnicodeEscapes | EncodeUnicodeEscapes
        | PrettyJson | CompactJson => {
            let ranges = transform_ranges(
                source,
                selections,
                matches!(command, Uppercase | Lowercase | Titlecase),
            );
            let mut edits = Vec::with_capacity(ranges.len());
            for range in ranges {
                let replacement = transforms::transform(command, &source[range.clone()])?;
                edits.push(Edit::new(range, replacement));
            }
            EditPlan {
                edits,
                ..EditPlan::default()
            }
        }
        InsertLineBreak => {
            let edits: Vec<_> = selections
                .iter()
                .map(|(range, _)| Edit::new(range.clone(), newline(source)))
                .collect();
            let after = selections
                .iter()
                .map(|(range, _)| {
                    let offset = map_offset(range.start, &edits, false);
                    (offset..offset, false)
                })
                .collect();
            EditPlan {
                edits,
                selections: Some(after),
                clipboard: None,
            }
        }
        CutToLineEnd => {
            let rope = Rope::from(source);
            let mut ranges: Vec<_> = selections
                .iter()
                .map(|(range, reversed)| {
                    let cursor = if *reversed { range.start } else { range.end };
                    if !range.is_empty() {
                        return range.clone();
                    }
                    let row = rope.offset_to_point(cursor).row;
                    let mut end = rope.line_end_offset(row);
                    if end > cursor && source.as_bytes().get(end - 1) == Some(&b'\r') {
                        end -= 1;
                    }
                    if cursor == end && end < source.len() {
                        end += if source.as_bytes()[end] == b'\r' {
                            2
                        } else {
                            1
                        };
                    }
                    cursor..end.min(source.len())
                })
                .collect();
            merge_ranges(&mut ranges);
            let clipboard = ranges
                .iter()
                .map(|range| &source[range.clone()])
                .collect::<Vec<_>>()
                .join("\n");
            EditPlan {
                edits: ranges
                    .into_iter()
                    .map(|range| Edit::new(range, ""))
                    .collect(),
                clipboard: (!clipboard.is_empty()).then_some(clipboard),
                ..EditPlan::default()
            }
        }
        _ => EditPlan::default(),
    };
    normalize_edits(source, &mut result.edits)?;
    Ok(result)
}

fn transform_ranges(
    source: &str,
    selections: &Selections,
    word_fallback: bool,
) -> Vec<Range<usize>> {
    if !word_fallback && selections.iter().all(|(range, _)| range.is_empty()) {
        return std::iter::once(0..source.len()).collect();
    }
    let mut ranges: Vec<_> = selections
        .iter()
        .filter_map(|(range, _)| {
            if !range.is_empty() {
                Some(range.clone())
            } else if word_fallback {
                super::selection::word_range(source, range.start)
            } else {
                None
            }
        })
        .collect();
    merge_ranges(&mut ranges);
    ranges
}

fn block_comment(
    source: &str,
    selections: &Selections,
    language: &str,
) -> Result<EditPlan, EditError> {
    let (open, close) = match language {
        "c" | "cpp" | "rust" | "javascript" | "typescript" | "tsx" | "java" | "csharp" | "css"
        | "go" | "php" | "swift" | "kotlin" | "scala" | "proto" | "sql" | "ld" => ("/*", "*/"),
        "html" | "markdown" | "svelte" | "astro" => ("<!--", "-->"),
        "lua" => ("--[[", "]]"),
        _ => return Err(EditError::Comment),
    };
    let mut ranges: Vec<_> = selections.iter().map(|(range, _)| range.clone()).collect();
    merge_ranges(&mut ranges);
    let mut edits = Vec::new();
    for range in ranges {
        let selected = &source[range.clone()];
        if let Some(inner) = selected
            .strip_prefix(open)
            .and_then(|text| text.strip_suffix(close))
        {
            let inner = inner.strip_prefix(' ').unwrap_or(inner);
            let inner = inner.strip_suffix(' ').unwrap_or(inner);
            edits.push(Edit::new(range, inner));
        } else if source[..range.start].ends_with(&format!("{open} "))
            && source[range.end..].starts_with(&format!(" {close}"))
        {
            edits.push(Edit::new(
                range.start - open.len() - 1..range.end + close.len() + 1,
                selected,
            ));
        } else if range.start >= open.len()
            && source[..range.start].ends_with(open)
            && source[range.end..].starts_with(close)
        {
            edits.push(Edit::new(
                range.start - open.len()..range.end + close.len(),
                selected,
            ));
        } else {
            if selected.contains(close) {
                return Err(EditError::NestedComment);
            }
            edits.push(Edit::new(range, format!("{open} {selected} {close}")));
        }
    }
    let mut after = map_selections(selections, &edits);
    for (index, (range, _)) in selections.iter().enumerate() {
        if range.is_empty()
            && let Some(edit) = edits.iter().find(|edit| edit.range == *range)
            && edit.replacement.starts_with(open)
        {
            let cursor = map_offset(range.start, &edits, false) + open.len() + 1;
            after[index] = (cursor..cursor, false);
        }
    }
    Ok(EditPlan {
        edits,
        selections: Some(after),
        clipboard: None,
    })
}

pub(super) fn normalize_edits(source: &str, edits: &mut Vec<Edit>) -> Result<(), EditError> {
    edits.retain(|edit| source[edit.range.clone()] != edit.replacement);
    edits.sort_by_key(|edit| (edit.range.start, edit.range.end));
    edits.dedup();
    if edits.windows(2).any(|pair| {
        pair[0].range.end > pair[1].range.start || pair[0].range.start == pair[1].range.start
    }) {
        return Err(EditError::Overlap);
    }
    Ok(())
}

pub(super) fn merge_ranges(ranges: &mut Vec<Range<usize>>) {
    ranges.sort_by_key(|range| (range.start, range.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges.drain(..) {
        if let Some(previous) = merged.last_mut()
            && (range.start < previous.end || *previous == range)
        {
            previous.end = previous.end.max(range.end);
        } else {
            merged.push(range);
        }
    }
    *ranges = merged;
}

pub(super) fn combine_edits(source: &str, edits: &[Edit]) -> Option<(Range<usize>, String)> {
    let range = edits.first()?.range.start..edits.last()?.range.end;
    let mut replacement = String::new();
    let mut previous = range.start;
    for edit in edits {
        replacement.push_str(&source[previous..edit.range.start]);
        replacement.push_str(&edit.replacement);
        previous = edit.range.end;
    }
    Some((range, replacement))
}

pub(super) fn map_selections(selections: &Selections, edits: &[Edit]) -> Selections {
    selections
        .iter()
        .map(|(range, reversed)| {
            let start = map_offset(range.start, edits, range.is_empty());
            let end = map_offset(range.end, edits, true);
            (start..end.max(start), *reversed)
        })
        .collect()
}

pub(super) fn map_offset(offset: usize, edits: &[Edit], right: bool) -> usize {
    let mut shift = 0isize;
    for edit in edits {
        if offset < edit.range.start || (offset == edit.range.start && !right) {
            break;
        }
        if offset <= edit.range.end {
            let within = if offset == edit.range.end {
                edit.replacement.len()
            } else {
                clip_boundary(&edit.replacement, offset - edit.range.start)
            };
            return (edit.range.start as isize + shift) as usize + within;
        }
        shift += edit.replacement.len() as isize - edit.range.len() as isize;
    }
    (offset as isize + shift) as usize
}

fn clip_boundary(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

pub(super) fn newline(source: &str) -> &'static str {
    source
        .find('\n')
        .filter(|&offset| offset > 0 && source.as_bytes()[offset - 1] == b'\r')
        .map_or("\n", |_| "\r\n")
}

pub(super) fn detect_indentation(source: &str) -> Option<(u8, bool)> {
    let mut tabs = 0usize;
    let mut widths = Vec::new();
    let mut previous = 0usize;
    for line in source.lines().take(4000) {
        if line.trim().is_empty() {
            continue;
        }
        if line.starts_with('\t') {
            tabs += 1;
            continue;
        }
        let width = line.bytes().take_while(|byte| *byte == b' ').count();
        if width > 0 {
            let delta = width.abs_diff(previous);
            if (2..=8).contains(&delta) {
                widths.push(delta);
            }
        }
        previous = width;
    }
    if tabs > widths.len() {
        return Some((4, false));
    }
    let width = widths.into_iter().reduce(|mut a, mut b| {
        while b != 0 {
            (a, b) = (b, a % b);
        }
        a
    })?;
    (width >= 2).then_some((width.min(8) as u8, true))
}
