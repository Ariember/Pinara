use std::ops::Range;

use super::{Edit, EditCommand, EditPlan, Selections, text};

pub(super) fn plan(command: EditCommand, source: &str, selected: &Selections) -> EditPlan {
    let mut edits = Vec::new();
    let mut destinations = Vec::new();
    for (index, (range, reversed)) in selected.iter().enumerate() {
        let value = &source[range.clone()];
        if value.contains('\n') {
            let mut start = range.start;
            for line in value.split_inclusive('\n') {
                let body = line.trim_end_matches(['\r', '\n']);
                let trimmed = body.trim_matches([' ', '\t']);
                if !trimmed.is_empty() {
                    let indent = body.len() - body.trim_start_matches([' ', '\t']).len();
                    edits.push(
                        inline_edit(
                            command,
                            source,
                            start + indent..start + indent + trimmed.len(),
                        )
                        .0,
                    );
                }
                start += line.len();
            }
        } else {
            let (edit, caret) = inline_edit(command, source, range.clone());
            let local = caret
                .map(|offset| offset..offset)
                .unwrap_or(0..edit.replacement.len());
            destinations.push((index, edit.range.start, local, *reversed));
            edits.push(edit);
        }
    }
    edits.sort_by_key(|edit| (edit.range.start, edit.range.end));
    edits.dedup();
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

fn inline_edit(command: EditCommand, source: &str, range: Range<usize>) -> (Edit, Option<usize>) {
    use EditCommand::*;
    let value = &source[range.clone()];
    if matches!(command, MarkdownLink | MarkdownImage) {
        let image = command == MarkdownImage;
        let prefix = if image { "![" } else { "[" };
        if let Some(label) = unwrap_link(value, prefix) {
            return (Edit::new(range, label), None);
        }
        let label = value
            .replace('\\', "\\\\")
            .replace('[', "\\[")
            .replace(']', "\\]");
        let result = format!("{prefix}{label}]()");
        let caret = result.len() - 1;
        return (Edit::new(range, result), Some(caret));
    }
    let marker = match command {
        MarkdownBold => "**".to_string(),
        MarkdownItalic => if (value.len() >= 2 && value.starts_with('_') && value.ends_with('_'))
            || (source[..range.start].ends_with('_') && source[range.end..].starts_with('_'))
        {
            "_"
        } else {
            "*"
        }
        .to_string(),
        MarkdownStrikethrough => "~~".to_string(),
        MarkdownHighlight => "==".to_string(),
        MarkdownInlineCode => {
            let count = value.bytes().take_while(|byte| *byte == b'`').count();
            let trailing = value.bytes().rev().take_while(|byte| *byte == b'`').count();
            if count > 0
                && value.len() >= count * 2
                && trailing == count
                && !value[count..value.len() - count]
                    .split(|character| character != '`')
                    .any(|run| run.len() == count)
            {
                let inner = &value[count..value.len() - count];
                let inner =
                    if inner.starts_with(' ') && inner.ends_with(' ') && !inner.trim().is_empty() {
                        &inner[1..inner.len() - 1]
                    } else {
                        inner
                    };
                return (Edit::new(range, inner), None);
            }
            let count = value
                .split(|character| character != '`')
                .map(str::len)
                .max()
                .unwrap_or(0)
                + 1;
            "`".repeat(count)
        }
        _ => return (Edit::new(range, value), None),
    };
    if command != MarkdownInlineCode
        && value.len() >= marker.len() * 2
        && value.starts_with(&marker)
        && value.ends_with(&marker)
        && (command != MarkdownItalic
            || (value
                .bytes()
                .take_while(|byte| *byte == marker.as_bytes()[0])
                .count()
                % 2
                == 1
                && value
                    .bytes()
                    .rev()
                    .take_while(|byte| *byte == marker.as_bytes()[0])
                    .count()
                    % 2
                    == 1))
    {
        return (
            Edit::new(range, &value[marker.len()..value.len() - marker.len()]),
            None,
        );
    }
    let surrounding = if command == MarkdownInlineCode {
        let left = source[..range.start]
            .bytes()
            .rev()
            .take_while(|byte| *byte == b'`')
            .count();
        let right = source[range.end..]
            .bytes()
            .take_while(|byte| *byte == b'`')
            .count();
        (left >= marker.len() && left == right).then_some(left)
    } else {
        (range.start >= marker.len()
            && source[..range.start].ends_with(&marker)
            && source[range.end..].starts_with(&marker)
            && (command != MarkdownItalic
                || (source[..range.start]
                    .bytes()
                    .rev()
                    .take_while(|byte| *byte == marker.as_bytes()[0])
                    .count()
                    % 2
                    == 1
                    && source[range.end..]
                        .bytes()
                        .take_while(|byte| *byte == marker.as_bytes()[0])
                        .count()
                        % 2
                        == 1)))
            .then_some(marker.len())
    };
    if let Some(length) = surrounding {
        return (
            Edit::new(range.start - length..range.end + length, value),
            None,
        );
    }
    let padding = if command == MarkdownInlineCode
        && !value.is_empty()
        && (value.starts_with(['`', ' ']) || value.ends_with(['`', ' ']))
        && !value.chars().all(|c| c == ' ')
    {
        " "
    } else {
        ""
    };
    let replacement = format!("{marker}{padding}{value}{padding}{marker}");
    let caret = range.is_empty().then_some(marker.len());
    (Edit::new(range, replacement), caret)
}

fn unwrap_link(value: &str, prefix: &str) -> Option<String> {
    let rest = value.strip_prefix(prefix)?;
    let mut escaped = false;
    let mut depth = 0;
    let mut label_end = None;
    for (offset, character) in rest.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match character {
            '\\' => escaped = true,
            '[' => depth += 1,
            ']' if depth == 0 => {
                label_end = Some(offset);
                break;
            }
            ']' => depth -= 1,
            _ => {}
        }
    }
    let label_end = label_end?;
    let target = rest[label_end + 1..].strip_prefix('(')?.strip_suffix(')')?;
    if target.contains('\n') {
        return None;
    }
    let mut depth = 0usize;
    escaped = false;
    for character in target.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        match character {
            '\\' => escaped = true,
            '(' => depth += 1,
            ')' => depth = depth.checked_sub(1)?,
            _ => {}
        }
    }
    if depth != 0 || escaped {
        return None;
    }
    let mut label = String::new();
    let mut characters = rest[..label_end].chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\\'
            && characters
                .peek()
                .is_some_and(|c| matches!(c, '[' | ']' | '\\'))
        {
            label.push(characters.next().expect("escaped character"));
        } else {
            label.push(character);
        }
    }
    Some(label)
}
