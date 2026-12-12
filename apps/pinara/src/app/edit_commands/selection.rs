use std::{collections::HashSet, ops::Range};

use gpui_kit::base::input::{EditorState, Rope, RopeExt as _};
use gpui_kit::{App, Entity};

use super::{EditCommand, MAX_SELECTIONS, history, text::Selections};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct SelectionLimit;

#[derive(Clone, Copy)]
pub(super) struct Rectangle {
    anchor_row: usize,
    anchor_column: usize,
    row: usize,
    column: usize,
}

pub(super) fn run(
    command: EditCommand,
    editor: &Entity<EditorState>,
    tab_width: usize,
    cx: &mut App,
) -> Result<bool, SelectionLimit> {
    use EditCommand::*;
    if !matches!(
        command,
        MoveToLineStart
            | MoveToLineEnd
            | PreviousParagraph
            | NextParagraph
            | SelectPreviousParagraph
            | SelectNextParagraph
            | ExpandSelection
            | ShrinkSelection
            | SelectNextOccurrence
            | SkipOccurrence
            | SelectAllOccurrences
            | RemoveSecondaryCursors
            | CursorsAtLineEnds
            | CursorUndo
            | CursorRedo
            | ColumnSelectUp
            | ColumnSelectDown
            | ColumnSelectLeft
            | ColumnSelectRight
            | JumpToBracket
    ) {
        return Ok(false);
    }
    match command {
        CursorUndo | CursorRedo => {
            history::cursor_step(editor, command == CursorUndo, cx);
            return Ok(true);
        }
        ShrinkSelection => {
            history::shrink(editor, cx);
            return Ok(true);
        }
        _ => {}
    }
    let current = editor.read(cx).selections();
    let source = editor.read(cx).text().to_string();
    let rope = editor.read(cx).text().clone();
    let selections = match command {
        SelectNextOccurrence | SkipOccurrence | SelectAllOccurrences => {
            occurrences(command, &source, &current)?
        }
        RemoveSecondaryCursors => current.iter().take(1).cloned().collect(),
        CursorsAtLineEnds => line_end_cursors(&rope, &current)?,
        ExpandSelection => {
            let pairs = bracket_pairs(&source);
            let selections = current
                .iter()
                .map(|(range, reversed)| (expand_range(&source, &rope, range, &pairs), *reversed))
                .collect();
            history::expand(editor, selections, cx);
            return Ok(true);
        }
        ColumnSelectUp | ColumnSelectDown | ColumnSelectLeft | ColumnSelectRight => {
            let mut rectangle = history::rectangle(editor, cx).unwrap_or_else(|| {
                let (range, reversed) = &current[0];
                let (anchor, head) = if *reversed {
                    (range.end, range.start)
                } else {
                    (range.start, range.end)
                };
                let anchor_row = rope.offset_to_point(anchor).row;
                let row = rope.offset_to_point(head).row;
                Rectangle {
                    anchor_row,
                    row,
                    anchor_column: display_column(
                        &source[rope.line_start_offset(anchor_row)..anchor],
                        tab_width,
                    ),
                    column: display_column(&source[rope.line_start_offset(row)..head], tab_width),
                }
            });
            match command {
                ColumnSelectUp => rectangle.row = rectangle.row.saturating_sub(1),
                ColumnSelectDown => rectangle.row = (rectangle.row + 1).min(rope.lines_len() - 1),
                ColumnSelectLeft => rectangle.column = rectangle.column.saturating_sub(1),
                ColumnSelectRight => rectangle.column += 1,
                _ => {}
            }
            let selections = rectangle_selections(&rope, rectangle, tab_width)?;
            history::select(editor, selections, cx);
            history::set_rectangle(editor, rectangle, cx);
            return Ok(true);
        }
        JumpToBracket => {
            let pairs = bracket_pairs(&source);
            current
                .iter()
                .map(|(range, reversed)| {
                    let cursor = if *reversed { range.start } else { range.end };
                    let target = matching_bracket(&source, cursor, &pairs).unwrap_or(cursor);
                    (target..target, false)
                })
                .collect()
        }
        _ => current
            .iter()
            .map(|(range, reversed)| {
                let cursor = if *reversed { range.start } else { range.end };
                let row = rope.offset_to_point(cursor).row;
                let target = match command {
                    MoveToLineStart => rope.line_start_offset(row),
                    MoveToLineEnd => line_content_end(&rope, row),
                    PreviousParagraph | SelectPreviousParagraph => paragraph(&rope, row, false),
                    _ => paragraph(&rope, row, true),
                };
                if matches!(command, SelectPreviousParagraph | SelectNextParagraph) {
                    let anchor = if *reversed { range.end } else { range.start };
                    (anchor.min(target)..anchor.max(target), target < anchor)
                } else {
                    (target..target, false)
                }
            })
            .collect(),
    };
    history::select(editor, selections, cx);
    Ok(true)
}

pub(super) fn occurrences(
    command: EditCommand,
    source: &str,
    current: &Selections,
) -> Result<Selections, SelectionLimit> {
    let Some((active, _)) = current.first() else {
        return Ok(current.clone());
    };
    let empty = active.is_empty();
    let query_range = if empty {
        let Some(range) = word_range(source, active.start) else {
            return Ok(current.clone());
        };
        range
    } else {
        active.clone()
    };
    if empty && command != EditCommand::SelectAllOccurrences {
        let mut result = current.clone();
        result[0] = (query_range, false);
        return Ok(result);
    }
    let query = &source[query_range.clone()];
    if query.is_empty() {
        return Ok(current.clone());
    }
    let matches = source.match_indices(query).filter_map(|(offset, _)| {
        let range = offset..offset + query.len();
        if empty
            && (source[..range.start]
                .chars()
                .next_back()
                .is_some_and(word_character)
                || source[range.end..]
                    .chars()
                    .next()
                    .is_some_and(word_character))
        {
            None
        } else {
            Some(range)
        }
    });
    if command == EditCommand::SelectAllOccurrences {
        let others = matches.filter(|range| *range != query_range);
        if others.clone().take(MAX_SELECTIONS).count() == MAX_SELECTIONS {
            return Err(SelectionLimit);
        }
        let mut selections: Selections = vec![(query_range.clone(), false)];
        selections.extend(others.map(|range| (range, false)));
        return Ok(selections);
    }
    let mut candidates = matches
        .clone()
        .filter(|range| range.start >= query_range.end)
        .chain(matches.take_while(|range| range.start < query_range.end));
    let next = candidates.find(|candidate| {
        !current.iter().any(|(selected, _)| {
            selected.start < candidate.end && candidate.start < selected.end
                || selected == candidate
        })
    });
    let Some(next) = next else {
        return Ok(current.clone());
    };
    let mut result = vec![(next, false)];
    result.extend(
        current
            .iter()
            .skip(usize::from(command == EditCommand::SkipOccurrence))
            .cloned(),
    );
    Ok(result)
}

pub(super) fn word_range(source: &str, cursor: usize) -> Option<Range<usize>> {
    let left = source[..cursor]
        .char_indices()
        .rev()
        .take_while(|(_, c)| word_character(*c))
        .last()
        .map_or(cursor, |(offset, _)| offset);
    let right = source[cursor..]
        .char_indices()
        .take_while(|(_, c)| word_character(*c))
        .last()
        .map_or(cursor, |(offset, c)| cursor + offset + c.len_utf8());
    (left != right).then_some(left..right)
}

fn word_character(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

fn paragraph(rope: &Rope, row: usize, forward: bool) -> usize {
    let blank = |row| rope.slice_line(row).to_string().trim().is_empty();
    if forward {
        let mut target = row + 1;
        while target < rope.lines_len() && !blank(target) {
            target += 1;
        }
        while target < rope.lines_len() && blank(target) {
            target += 1;
        }
        if target == rope.lines_len() {
            rope.len()
        } else {
            rope.line_start_offset(target)
        }
    } else {
        let mut target = row.saturating_sub(1);
        while target > 0 && blank(target) {
            target -= 1;
        }
        while target > 0 && !blank(target - 1) {
            target -= 1;
        }
        rope.line_start_offset(target)
    }
}

fn line_content_end(rope: &Rope, row: usize) -> usize {
    let end = rope.line_end_offset(row);
    if end > 0 && rope.char_at(end - 1) == Some('\r') {
        end - 1
    } else {
        end
    }
}

pub(super) fn line_end_cursors(
    rope: &Rope,
    current: &Selections,
) -> Result<Selections, SelectionLimit> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for (range, _) in current {
        let first = rope.offset_to_point(range.start).row;
        let mut last = rope.offset_to_point(range.end).row;
        if !range.is_empty() && last > first && range.end == rope.line_start_offset(last) {
            last -= 1;
        }
        if last - first >= MAX_SELECTIONS {
            return Err(SelectionLimit);
        }
        for row in first..=last {
            if !seen.insert(row) {
                continue;
            }
            if result.len() == MAX_SELECTIONS {
                return Err(SelectionLimit);
            }
            let end = line_content_end(rope, row);
            result.push((end..end, false));
        }
    }
    Ok(result)
}

fn display_column(text: &str, tab_width: usize) -> usize {
    text.chars().fold(0, |column, character| {
        column
            + if character == '\t' {
                tab_width - column % tab_width
            } else {
                1
            }
    })
}

fn byte_column(text: &str, target: usize, tab_width: usize) -> usize {
    let mut column = 0;
    for (offset, character) in text.char_indices() {
        if column >= target {
            return offset;
        }
        let next = column
            + if character == '\t' {
                tab_width - column % tab_width
            } else {
                1
            };
        if next > target {
            return offset;
        }
        column = next;
    }
    text.len()
}

fn rectangle_selections(
    rope: &Rope,
    rectangle: Rectangle,
    tab_width: usize,
) -> Result<Selections, SelectionLimit> {
    if rectangle.anchor_row.abs_diff(rectangle.row) >= MAX_SELECTIONS {
        return Err(SelectionLimit);
    }
    let start = rectangle.anchor_column.min(rectangle.column);
    let end = rectangle.anchor_column.max(rectangle.column);
    let rows = rectangle.anchor_row.min(rectangle.row)..=rectangle.anchor_row.max(rectangle.row);
    let mut selections: Vec<_> = rows
        .map(|row| {
            let line = rope.slice_line(row).to_string();
            let line = line.strip_suffix('\r').unwrap_or(&line);
            let base = rope.line_start_offset(row);
            (
                base + byte_column(line, start, tab_width)
                    ..base + byte_column(line, end, tab_width),
                rectangle.column < rectangle.anchor_column,
            )
        })
        .collect();
    let active = rectangle.row - rectangle.row.min(rectangle.anchor_row);
    selections.swap(0, active);
    Ok(selections)
}

pub(super) fn bracket_pairs(source: &str) -> Vec<(usize, usize)> {
    let mut stack: Vec<(u8, usize)> = Vec::new();
    let mut result = Vec::new();
    let bytes = source.as_bytes();
    let mut offset = 0;
    while offset < bytes.len() {
        match bytes[offset] {
            b'"' | b'\'' => {
                let quote = bytes[offset];
                offset += 1;
                while offset < bytes.len() {
                    if bytes[offset] == b'\\' {
                        offset = (offset + 2).min(bytes.len());
                    } else if bytes[offset] == quote {
                        offset += 1;
                        break;
                    } else {
                        offset += 1;
                    }
                }
            }
            b'/' if bytes.get(offset + 1) == Some(&b'/') => {
                while offset < bytes.len() && bytes[offset] != b'\n' {
                    offset += 1;
                }
            }
            b'/' if bytes.get(offset + 1) == Some(&b'*') => {
                offset += 2;
                while offset < bytes.len()
                    && !(bytes[offset] == b'*' && bytes.get(offset + 1) == Some(&b'/'))
                {
                    offset += 1;
                }
                offset = (offset + 2).min(bytes.len());
            }
            open @ (b'(' | b'[' | b'{') => {
                stack.push((open, offset));
                offset += 1;
            }
            close @ (b')' | b']' | b'}') => {
                if let Some((open, start)) = stack.pop()
                    && matches!((open, close), (b'(', b')') | (b'[', b']') | (b'{', b'}'))
                {
                    result.push((start, offset));
                } else {
                    stack.clear();
                }
                offset += 1;
            }
            _ => offset += 1,
        }
    }
    result
}

fn matching_bracket(source: &str, cursor: usize, pairs: &[(usize, usize)]) -> Option<usize> {
    for position in [Some(cursor), cursor.checked_sub(1)].into_iter().flatten() {
        if !source
            .as_bytes()
            .get(position)
            .is_some_and(|byte| b"()[]{}".contains(byte))
        {
            continue;
        }
        if let Some(&(open, close)) = pairs
            .iter()
            .find(|&&(open, close)| open == position || close == position)
        {
            return Some(if open == position { close } else { open });
        }
    }
    pairs
        .iter()
        .filter(|&&(open, close)| open < cursor && cursor < close)
        .min_by_key(|&&(open, close)| close - open)
        .map(|&(_, close)| close)
}

fn expand_range(
    source: &str,
    rope: &Rope,
    range: &Range<usize>,
    pairs: &[(usize, usize)],
) -> Range<usize> {
    let mut candidates = Vec::new();
    if let Some(word) = word_range(source, range.start) {
        candidates.push(word);
    }
    for &(open, close) in pairs {
        candidates.extend([open + 1..close, open..close + 1]);
    }
    let first = rope.offset_to_point(range.start).row;
    let last = rope.offset_to_point(range.end).row;
    let start = rope.line_start_offset(first);
    let end = line_content_end(rope, last);
    let line = &source[start..end];
    let trimmed = line.trim();
    if !trimmed.is_empty() {
        let leading = line.len() - line.trim_start().len();
        candidates.push(start + leading..start + leading + trimmed.len());
    }
    candidates.push(
        start
            ..(rope.line_end_offset(last) + usize::from(rope.line_end_offset(last) < source.len()))
                .min(source.len()),
    );
    candidates.push(0..source.len());
    candidates
        .into_iter()
        .filter(|candidate| {
            candidate.start <= range.start && candidate.end >= range.end && candidate != range
        })
        .min_by_key(|candidate| candidate.len())
        .unwrap_or_else(|| range.clone())
}
