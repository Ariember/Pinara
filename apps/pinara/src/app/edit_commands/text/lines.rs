use std::ops::Range;

use super::{Edit, EditCommand, EditError, EditPlan, Selections, map_offset, newline};

#[derive(Clone, Copy)]
struct Line {
    start: usize,
    content_end: usize,
    end: usize,
}

fn lines(source: &str) -> Vec<Line> {
    let mut result = Vec::new();
    let mut start = 0;
    for raw in source.split_inclusive('\n') {
        let content = raw
            .strip_suffix('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .unwrap_or(raw);
        result.push(Line {
            start,
            content_end: start + content.len(),
            end: start + raw.len(),
        });
        start += raw.len();
    }
    if result.is_empty() || source.ends_with('\n') {
        result.push(Line {
            start,
            content_end: start,
            end: start,
        });
    }
    result
}

fn row_at(lines: &[Line], offset: usize) -> usize {
    lines
        .partition_point(|line| line.start <= offset)
        .saturating_sub(1)
}

fn groups(lines: &[Line], selections: &Selections) -> Vec<Range<usize>> {
    let mut groups: Vec<_> = selections
        .iter()
        .map(|(range, _)| {
            let first = row_at(lines, range.start);
            let mut last = row_at(lines, range.end);
            if !range.is_empty() && last > first && range.end == lines[last].start {
                last -= 1;
            }
            first..last + 1
        })
        .collect();
    groups.sort_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in groups {
        if let Some(previous) = merged.last_mut()
            && range.start <= previous.end
        {
            previous.end = previous.end.max(range.end);
        } else {
            merged.push(range);
        }
    }
    merged
}

pub(super) fn plan(
    command: EditCommand,
    source: &str,
    selections: &Selections,
    language: &str,
    tab_width: usize,
) -> Result<EditPlan, EditError> {
    use EditCommand::*;
    let lines = lines(source);
    let groups = if matches!(
        command,
        SortLinesAscending
            | SortLinesDescending
            | TrimTrailingWhitespace
            | IndentationToSpaces
            | IndentationToTabs
    ) && selections.iter().all(|(range, _)| range.is_empty())
    {
        let end = lines
            .len()
            .saturating_sub(usize::from(source.ends_with('\n')));
        std::iter::once(0..end).collect()
    } else {
        groups(&lines, selections)
    };
    match command {
        MoveLinesUp | MoveLinesDown => {
            return Ok(move_lines(command, source, selections, &lines, &groups));
        }
        CopyLinesUp | CopyLinesDown => {
            return Ok(copy_lines(command, source, selections, &lines, &groups));
        }
        InsertLineAbove | InsertLineBelow => {
            return Ok(insert_lines(command, source, selections, &lines));
        }
        ToggleLineComment => return line_comments(source, &lines, &groups, language),
        _ => {}
    }
    let mut result = EditPlan::default();
    for mut group in groups {
        if group.is_empty() {
            continue;
        }
        if command == JoinLines && group.len() == 1 {
            group.end = (group.end + 1).min(lines.len());
        }
        let first = lines[group.start];
        let last = lines[group.end - 1];
        match command {
            DeleteLine => {
                let start = if last.end == source.len()
                    && last.content_end == last.end
                    && group.start > 0
                {
                    lines[group.start - 1].content_end
                } else {
                    first.start
                };
                result.edits.push(Edit::new(start..last.end, ""));
            }
            JoinLines => {
                if group.len() < 2 {
                    continue;
                }
                let mut joined = source[first.start..first.content_end]
                    .trim_end_matches([' ', '\t'])
                    .to_string();
                for line in &lines[group.start + 1..group.end] {
                    let text = source[line.start..line.content_end].trim_matches([' ', '\t']);
                    if !text.is_empty() {
                        if !joined.is_empty() {
                            joined.push(' ');
                        }
                        joined.push_str(text);
                    }
                }
                joined.push_str(&source[last.content_end..last.end]);
                result.edits.push(Edit::new(first.start..last.end, joined));
            }
            SortLinesAscending | SortLinesDescending => {
                let mut contents: Vec<_> = lines[group.clone()]
                    .iter()
                    .map(|line| &source[line.start..line.content_end])
                    .collect();
                contents.sort();
                if command == SortLinesDescending {
                    contents.reverse();
                }
                let mut sorted = String::new();
                for (text, line) in contents.iter().zip(&lines[group]) {
                    sorted.push_str(text);
                    sorted.push_str(&source[line.content_end..line.end]);
                }
                result.edits.push(Edit::new(first.start..last.end, sorted));
            }
            TrimTrailingWhitespace => {
                for line in &lines[group] {
                    let text = &source[line.start..line.content_end];
                    let trimmed = text.trim_end_matches([' ', '\t']);
                    result
                        .edits
                        .push(Edit::new(line.start + trimmed.len()..line.content_end, ""));
                }
            }
            IndentationToSpaces | IndentationToTabs => {
                for line in &lines[group] {
                    let text = &source[line.start..line.content_end];
                    let old = text.len() - text.trim_start_matches([' ', '\t']).len();
                    let width = text[..old].bytes().fold(0, |column, byte| {
                        if byte == b'\t' {
                            column + tab_width - column % tab_width
                        } else {
                            column + 1
                        }
                    });
                    let replacement = if command == IndentationToSpaces {
                        " ".repeat(width)
                    } else {
                        format!(
                            "{}{}",
                            "\t".repeat(width / tab_width),
                            " ".repeat(width % tab_width)
                        )
                    };
                    result
                        .edits
                        .push(Edit::new(line.start..line.start + old, replacement));
                }
            }
            _ => {}
        }
    }
    Ok(result)
}

fn move_lines(
    command: EditCommand,
    source: &str,
    selections: &Selections,
    old: &[Line],
    groups: &[Range<usize>],
) -> EditPlan {
    let mut order: Vec<usize> = (0..old.len()).collect();
    let mut edits = Vec::new();
    for group in groups {
        let affected = if command == EditCommand::MoveLinesUp {
            if group.start == 0 {
                continue;
            }
            let affected = group.start - 1..group.end;
            order[affected.clone()].rotate_left(1);
            affected
        } else {
            if group.end == old.len() {
                continue;
            }
            let affected = group.start..group.end + 1;
            order[affected.clone()].rotate_right(1);
            affected
        };
        let mut replacement = String::new();
        for row in affected.clone() {
            let moved = old[order[row]];
            replacement.push_str(&source[moved.start..moved.content_end]);
            replacement.push_str(&source[old[row].content_end..old[row].end]);
        }
        edits.push(Edit::new(
            old[affected.start].start..old[affected.end - 1].end,
            replacement,
        ));
    }
    let mut new_source = String::with_capacity(source.len());
    let mut inverse = vec![0; old.len()];
    for (row, original) in order.iter().copied().enumerate() {
        inverse[original] = row;
        new_source.push_str(&source[old[original].start..old[original].content_end]);
        new_source.push_str(&source[old[row].content_end..old[row].end]);
    }
    let new = lines(&new_source);
    let map = |offset, exclusive_end| {
        let mut row = row_at(old, offset);
        if exclusive_end && row > 0 && offset == old[row].start {
            row -= 1;
            return new[inverse[row]].end;
        }
        let target = new[inverse[row]];
        target.start + (offset - old[row].start).min(target.content_end - target.start)
    };
    let after = selections
        .iter()
        .map(|(range, reversed)| {
            let start = map(range.start, false);
            let end = map(range.end, !range.is_empty());
            (start.min(end)..start.max(end), *reversed)
        })
        .collect();
    EditPlan {
        edits,
        selections: Some(after),
        clipboard: None,
    }
}

fn copy_lines(
    command: EditCommand,
    source: &str,
    selections: &Selections,
    lines: &[Line],
    groups: &[Range<usize>],
) -> EditPlan {
    let eol = newline(source);
    let mut edits = Vec::new();
    let mut blocks = Vec::new();
    for group in groups {
        let range = lines[group.start].start..lines[group.end - 1].end;
        let original = &source[range.clone()];
        let separator = if original.ends_with('\n') { "" } else { eol };
        let second = original.len() + separator.len();
        edits.push(Edit::new(
            range.clone(),
            format!("{original}{separator}{original}"),
        ));
        blocks.push((group.clone(), range.start, second));
    }
    let after = selections
        .iter()
        .map(|(selection, reversed)| {
            let row = row_at(lines, selection.start);
            let (_, start, second) = blocks
                .iter()
                .find(|(group, _, _)| group.contains(&row))
                .expect("selection group");
            let copied_start = map_offset(*start, &edits, false)
                + if command == EditCommand::CopyLinesDown {
                    *second
                } else {
                    0
                };
            (
                copied_start + selection.start - start..copied_start + selection.end - start,
                *reversed,
            )
        })
        .collect();
    EditPlan {
        edits,
        selections: Some(after),
        clipboard: None,
    }
}

fn insert_lines(
    command: EditCommand,
    source: &str,
    selections: &Selections,
    lines: &[Line],
) -> EditPlan {
    let eol = newline(source);
    let mut edits = Vec::new();
    let mut targets = Vec::new();
    for (selection, reversed) in selections {
        let cursor = if *reversed {
            selection.start
        } else {
            selection.end
        };
        let line = lines[row_at(lines, cursor)];
        let text = &source[line.start..line.content_end];
        let indent = &text[..text.len() - text.trim_start_matches([' ', '\t']).len()];
        let (offset, prefix, suffix) = if command == EditCommand::InsertLineAbove {
            (line.start, "", eol)
        } else if line.end == line.content_end {
            (line.end, eol, "")
        } else {
            (line.end, "", eol)
        };
        edits.push(Edit::new(
            offset..offset,
            format!("{prefix}{indent}{suffix}"),
        ));
        targets.push((offset, prefix.len() + indent.len()));
    }
    edits.sort_by_key(|edit| edit.range.start);
    edits.dedup();
    let after = targets
        .into_iter()
        .map(|(offset, prefix)| {
            let cursor = map_offset(offset, &edits, false) + prefix;
            (cursor..cursor, false)
        })
        .collect();
    EditPlan {
        edits,
        selections: Some(after),
        clipboard: None,
    }
}

fn line_comments(
    source: &str,
    lines: &[Line],
    groups: &[Range<usize>],
    language: &str,
) -> Result<EditPlan, EditError> {
    let marker = match language {
        "c" | "cpp" | "rust" | "javascript" | "typescript" | "tsx" | "java" | "csharp" | "go"
        | "php" | "swift" | "kotlin" | "scala" | "proto" | "zig" | "plaintext" => "//",
        "python" | "bash" | "toml" | "yaml" | "cmake" | "make" | "ruby" | "graphql" => "#",
        "lua" | "sql" => "--",
        _ => return Err(EditError::Comment),
    };
    let mut result = EditPlan::default();
    for group in groups {
        let rows: Vec<_> = lines[group.clone()]
            .iter()
            .filter_map(|line| {
                let content = &source[line.start..line.content_end];
                let trimmed = content.trim_start_matches([' ', '\t']);
                (!trimmed.is_empty()).then_some((line, content.len() - trimmed.len(), trimmed))
            })
            .collect();
        let remove = rows.iter().all(|(_, _, text)| text.starts_with(marker));
        let indent = rows.iter().map(|(_, indent, _)| *indent).min().unwrap_or(0);
        for (line, own_indent, text) in rows {
            if remove {
                let start = line.start + own_indent;
                let length = marker.len() + usize::from(text[marker.len()..].starts_with(' '));
                result.edits.push(Edit::new(start..start + length, ""));
            } else {
                let start = line.start + indent;
                result
                    .edits
                    .push(Edit::new(start..start, format!("{marker} ")));
            }
        }
    }
    Ok(result)
}
