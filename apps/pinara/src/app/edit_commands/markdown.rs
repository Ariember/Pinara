mod block;
mod inline;

use std::collections::HashMap;
use std::ops::Range;

use gpui_kit::base::input::{Rope, RopeExt as _};

use super::EditCommand;
use super::text::{self, Edit, EditError, EditPlan, Selections};

#[cfg(test)]
mod tests;

pub(super) fn is_command(command: EditCommand) -> bool {
    use EditCommand::*;
    matches!(
        command,
        MarkdownHeading1
            | MarkdownHeading2
            | MarkdownHeading3
            | MarkdownHeading4
            | MarkdownHeading5
            | MarkdownHeading6
            | MarkdownParagraph
            | MarkdownBold
            | MarkdownItalic
            | MarkdownStrikethrough
            | MarkdownHighlight
            | MarkdownInlineCode
            | MarkdownQuote
            | MarkdownOrderedList
            | MarkdownUnorderedList
            | MarkdownTaskList
            | MarkdownCodeBlock
            | MarkdownMathBlock
            | MarkdownLink
            | MarkdownTable
            | MarkdownImage
    )
}

pub(super) fn plan(
    command: EditCommand,
    source: &str,
    selected: &Selections,
) -> Result<EditPlan, EditError> {
    use EditCommand::*;
    let mut plan = match command {
        MarkdownHeading1
        | MarkdownHeading2
        | MarkdownHeading3
        | MarkdownHeading4
        | MarkdownHeading5
        | MarkdownHeading6
        | MarkdownParagraph
        | MarkdownQuote
        | MarkdownOrderedList
        | MarkdownUnorderedList
        | MarkdownTaskList => line_markup(command, source, selected),
        MarkdownCodeBlock | MarkdownMathBlock | MarkdownTable => {
            block::plan(command, source, selected)
        }
        _ => inline::plan(command, source, selected),
    };
    text::normalize_edits(source, &mut plan.edits)?;
    Ok(plan)
}

fn line_ranges(source: &str, selected: &Selections) -> Vec<Range<usize>> {
    let rope = Rope::from(source);
    let mut ranges = Vec::new();
    for (range, _) in selected {
        let first = rope.offset_to_point(range.start).row;
        let mut last = rope.offset_to_point(range.end).row;
        if !range.is_empty() && last > first && rope.line_start_offset(last) == range.end {
            last -= 1;
        }
        for row in first..=last {
            let start = rope.line_start_offset(row);
            let mut end = rope.line_end_offset(row);
            if end > start && source.as_bytes()[end - 1] == b'\r' {
                end -= 1;
            }
            ranges.push(start..end);
        }
    }
    ranges.sort_by_key(|range| range.start);
    ranges.dedup();
    ranges
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListKind {
    Bulleted,
    Numbered,
    Task,
}

struct Prefix {
    indent: usize,
    container: usize,
    content: usize,
    kind: Option<ListKind>,
    checked: bool,
}

fn prefix(line: &str) -> Prefix {
    let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
    let mut container = indent;
    while line[container..].starts_with('>') {
        container += 1;
        container +=
            line[container..].len() - line[container..].trim_start_matches([' ', '\t']).len();
    }
    let body = &line[container..];
    let digits = body.bytes().take_while(u8::is_ascii_digit).count();
    let (mut kind, marker) = if matches!(body.as_bytes().first(), Some(b'-' | b'+' | b'*'))
        && body.as_bytes().get(1).is_some_and(u8::is_ascii_whitespace)
    {
        (Some(ListKind::Bulleted), 1)
    } else if digits > 0
        && matches!(body.as_bytes().get(digits), Some(b'.' | b')'))
        && body
            .as_bytes()
            .get(digits + 1)
            .is_some_and(u8::is_ascii_whitespace)
    {
        (Some(ListKind::Numbered), digits + 1)
    } else {
        (None, 0)
    };
    let mut content = container + marker;
    if marker > 0 {
        content += line[content..].len() - line[content..].trim_start_matches([' ', '\t']).len();
    }
    let mut checked = false;
    if kind.is_some()
        && matches!(line.get(content..content + 3), Some("[ ]" | "[x]" | "[X]"))
        && (content + 3 == line.len()
            || line
                .as_bytes()
                .get(content + 3)
                .is_some_and(u8::is_ascii_whitespace))
    {
        checked = line.as_bytes()[content + 1] != b' ';
        kind = Some(ListKind::Task);
        content += 3;
        content += line[content..].len() - line[content..].trim_start_matches([' ', '\t']).len();
    }
    Prefix {
        indent,
        container,
        content,
        kind,
        checked,
    }
}

fn heading_prefix(text: &str) -> (usize, usize) {
    let hashes = text.bytes().take_while(|byte| *byte == b'#').count();
    if (1..=6).contains(&hashes)
        && (hashes == text.len() || text.as_bytes()[hashes].is_ascii_whitespace())
    {
        let spaces = text[hashes..].len() - text[hashes..].trim_start_matches([' ', '\t']).len();
        (hashes, hashes + spaces)
    } else {
        (0, 0)
    }
}

fn line_markup(command: EditCommand, source: &str, selected: &Selections) -> EditPlan {
    use EditCommand::*;
    let lines = line_ranges(source, selected);
    let parsed: Vec<_> = lines
        .iter()
        .map(|range| prefix(&source[range.clone()]))
        .collect();
    let heading = match command {
        MarkdownHeading1 => Some(1),
        MarkdownHeading2 => Some(2),
        MarkdownHeading3 => Some(3),
        MarkdownHeading4 => Some(4),
        MarkdownHeading5 => Some(5),
        MarkdownHeading6 => Some(6),
        MarkdownParagraph => Some(0),
        _ => None,
    };
    let kind = match command {
        MarkdownOrderedList => Some(ListKind::Numbered),
        MarkdownUnorderedList => Some(ListKind::Bulleted),
        MarkdownTaskList => Some(ListKind::Task),
        _ => None,
    };
    let toggle_heading = heading.is_some_and(|level| {
        level > 0
            && lines.iter().zip(&parsed).all(|(range, part)| {
                heading_prefix(&source[range.start + part.content..range.end]).0 == level
            })
    });
    let remove_list = kind.is_some() && parsed.iter().all(|part| part.kind == kind);
    let remove_quote = lines
        .iter()
        .zip(&parsed)
        .all(|(range, part)| source[range.start + part.indent..].starts_with('>'));
    let checked = parsed.iter().all(|part| part.checked);
    let mut counters: HashMap<&str, usize> = HashMap::new();
    let mut edits = Vec::new();
    let mut previous_end = None;
    for (range, part) in lines.iter().zip(&parsed) {
        if let Some(end) = previous_end
            && !matches!(&source[end..range.start], "\n" | "\r\n")
        {
            counters.clear();
        }
        previous_end = Some(range.end);
        let line = &source[range.clone()];
        if let Some(level) = heading {
            let (_, old_length) = heading_prefix(&line[part.content..]);
            let marker = if level == 0 || toggle_heading {
                String::new()
            } else {
                format!("{} ", "#".repeat(level))
            };
            edits.push(Edit::new(
                range.start + part.content..range.start + part.content + old_length,
                marker,
            ));
        } else if command == MarkdownQuote {
            let start = range.start + part.indent;
            let length = if remove_quote {
                1 + usize::from(source[start + 1..].starts_with(' '))
            } else {
                0
            };
            edits.push(Edit::new(
                start..start + length,
                if remove_quote { "" } else { "> " },
            ));
        } else if let Some(kind) = kind {
            let marker = match kind {
                ListKind::Task if remove_list => {
                    if checked {
                        "- [ ] ".into()
                    } else {
                        "- [x] ".into()
                    }
                }
                _ if remove_list => String::new(),
                ListKind::Bulleted => "- ".into(),
                ListKind::Task => "- [ ] ".into(),
                ListKind::Numbered => {
                    counters.retain(|container, _| container.len() <= part.container);
                    let counter = counters.entry(&line[..part.container]).or_default();
                    *counter += 1;
                    format!("{counter}. ")
                }
            };
            edits.push(Edit::new(
                range.start + part.container..range.start + part.content,
                marker,
            ));
        }
    }
    EditPlan {
        edits,
        ..EditPlan::default()
    }
}
