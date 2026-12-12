use std::ops::Range;

use super::{Edit, EditCommand, EditPlan, Selections, text};

use super::line_ranges;

fn block_ranges(source: &str, selected: &Selections) -> Vec<Range<usize>> {
    let mut result: Vec<Range<usize>> = Vec::new();
    for range in line_ranges(source, selected) {
        if let Some(previous) = result.last_mut()
            && matches!(&source[previous.end..range.start], "\n" | "\r\n")
        {
            previous.end = range.end;
        } else {
            result.push(range);
        }
    }
    result
}

pub(super) fn plan(command: EditCommand, source: &str, selected: &Selections) -> EditPlan {
    let eol = text::newline(source);
    let ranges = block_ranges(source, selected);
    let mut edits = Vec::new();
    let mut destinations = Vec::new();
    for range in ranges {
        let body = &source[range.clone()];
        let (replacement, prefix, removed) = if command == EditCommand::MarkdownTable {
            (table(body, eol), 2, 0)
        } else if let Some((inner, offset)) = unwrap_block(body, command) {
            (inner.to_string(), 0, offset)
        } else {
            let fence = if command == EditCommand::MarkdownMathBlock {
                "$$".to_string()
            } else {
                "`".repeat(
                    (body
                        .split(|character| character != '`')
                        .map(str::len)
                        .max()
                        .unwrap_or(0)
                        + 1)
                    .max(3),
                )
            };
            let prefix = fence.len() + eol.len();
            (format!("{fence}{eol}{body}{eol}{fence}"), prefix, 0)
        };
        for (index, (selection, reversed)) in selected.iter().enumerate() {
            if range.start <= selection.start && selection.end <= range.end {
                let local = if selection.is_empty() {
                    let cursor = if command == EditCommand::MarkdownTable {
                        prefix
                    } else {
                        (prefix + (selection.start - range.start).saturating_sub(removed))
                            .min(replacement.len())
                    };
                    cursor..cursor
                } else {
                    0..replacement.len()
                };
                destinations.push((index, range.start, local, *reversed));
            }
        }
        edits.push(Edit::new(range, replacement));
    }
    let mut after = text::map_selections(selected, &edits);
    for (index, start, local, reversed) in destinations {
        let base = text::map_offset(start, &edits, false);
        after[index] = (base + local.start..base + local.end, reversed);
    }
    EditPlan {
        edits,
        selections: Some(after),
        clipboard: None,
    }
}

fn unwrap_block(body: &str, command: EditCommand) -> Option<(&str, usize)> {
    let first_end = body.find('\n')?;
    let last_start = body.rfind('\n')?;
    if first_end == last_start {
        return None;
    }
    let first = body[..first_end].trim();
    let last = body[last_start + 1..].trim();
    let matched = if command == EditCommand::MarkdownMathBlock {
        first == "$$" && last == "$$"
    } else {
        let marker = first.chars().next()?;
        let count = first
            .chars()
            .take_while(|character| *character == marker)
            .count();
        matches!(marker, '`' | '~')
            && count >= 3
            && last.len() >= count
            && last.chars().all(|character| character == marker)
    };
    if !matched {
        return None;
    }
    let end = if body.as_bytes()[last_start - 1] == b'\r' {
        last_start - 1
    } else {
        last_start
    };
    Some((&body[first_end + 1..end], first_end + 1))
}

fn table(body: &str, eol: &str) -> String {
    let rows: Vec<(Vec<&str>, &str)> = if body.is_empty() {
        vec![(vec!["", ""], eol), (vec!["", ""], "")]
    } else {
        body.split_inclusive('\n')
            .chain(body.ends_with('\n').then_some(""))
            .map(|line| {
                let content = line
                    .strip_suffix("\r\n")
                    .or_else(|| line.strip_suffix('\n'))
                    .unwrap_or(line);
                (content.split('\t').collect(), &line[content.len()..])
            })
            .collect()
    };
    let columns = rows.iter().map(|(row, _)| row.len()).max().unwrap_or(2);
    let mut result = String::new();
    for (index, (row, ending)) in rows.iter().enumerate() {
        let mut line = String::from("|");
        for column in 0..columns {
            let value = row
                .get(column)
                .copied()
                .unwrap_or("")
                .replace('\\', "\\\\")
                .replace('|', "\\|");
            line.push_str(&format!(" {value} |"));
        }
        result.push_str(&line);
        if index == 0 {
            result.push_str(if ending.is_empty() { eol } else { ending });
            result.push_str(&format!("|{}", " --- |".repeat(columns)));
        }
        result.push_str(ending);
    }
    if rows.len() == 1 {
        result.push_str(&format!("{eol}|{}", "  |".repeat(columns)));
    }
    result
}
