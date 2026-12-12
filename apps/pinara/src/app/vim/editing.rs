use std::ops::Range;

use gpui_kit::base::input::{EditorState, RopeExt as _};
use gpui_kit::{App, Entity, Window};

use super::motions::{self, select};
use super::state::{Effect, Operator, Register};

pub(super) fn operate(
    editor: &Entity<EditorState>,
    mut range: Range<usize>,
    linewise: bool,
    operator: Operator,
    register: &mut Register,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let text = editor.read(cx).text().clone();
    let mut copied = text.slice(range.clone()).to_string();
    let eol = if copied.contains("\r\n") || text.slice_line(0).to_string().ends_with('\r') {
        "\r\n"
    } else {
        "\n"
    };
    if linewise && !copied.ends_with('\n') {
        copied.push_str(eol);
    }
    let has_copy = !range.is_empty() || linewise;
    if has_copy {
        *register = Register {
            text: copied,
            linewise,
        };
    }
    if operator == Operator::Yank {
        select(editor, range.start..range.start, cx);
        return has_copy;
    }
    let replacement = if linewise && operator == Operator::Change && range.end < text.len() {
        eol
    } else {
        ""
    };
    // Removing an unterminated last line also removes its preceding line separator.
    if linewise
        && operator == Operator::Delete
        && range.end == text.len()
        && range.start > 0
        && text.char_at(range.start - 1) == Some('\n')
        && (range.start == text.len()
            || !text.slice_line(text.lines_len() - 1).to_string().is_empty())
    {
        range.start -= 1;
        if range.start > 0 && text.char_at(range.start - 1) == Some('\r') {
            range.start -= 1;
        }
    }
    let caret = range.start;
    editor.update(cx, |state, cx| {
        state.set_selected_range(range, cx);
        state.replace(replacement, window, cx);
        state.set_selected_range(caret..caret, cx);
    });
    if operator == Operator::Delete {
        motions::normal_cursor(editor, caret, window, cx);
    }
    has_copy
}

pub(super) fn paste(
    editor: &Entity<EditorState>,
    register: &Register,
    before: bool,
    count: usize,
    selected: Option<Range<usize>>,
    window: &mut Window,
    cx: &mut App,
) -> Effect {
    if register.text.is_empty() {
        return Effect::None;
    }
    // shortcut: repeated paste is capped at 16 MiB, use ordinary paste for larger payloads.
    if register
        .text
        .len()
        .checked_mul(count)
        .is_none_or(|size| size > 16 * 1024 * 1024)
    {
        return Effect::CountLimit;
    }
    let text = editor.read(cx).text().clone();
    let cursor = editor.read(cx).cursor();
    let mut replacement = register.text.repeat(count);
    let range = if let Some(range) = selected {
        range
    } else if register.linewise {
        let row = text.offset_to_point(cursor).row;
        let at = if before {
            text.line_start_offset(row)
        } else if row + 1 < text.lines_len() {
            text.line_start_offset(row + 1)
        } else {
            let eol = if replacement.ends_with("\r\n") {
                "\r\n"
            } else {
                "\n"
            };
            // The line separator belongs before a paste after an unterminated final line.
            replacement.truncate(replacement.len() - eol.len());
            replacement.insert_str(0, eol);
            text.len()
        };
        at..at
    } else {
        let at = if before {
            cursor
        } else {
            motions::boundary(editor, cursor, true, window, cx)
                .min(motions::line_bounds(&text, cursor).end)
        };
        at..at
    };
    let start = range.start;
    let caret = if register.linewise {
        start
            + if replacement.starts_with("\r\n") {
                2
            } else if replacement.starts_with('\n') {
                1
            } else {
                0
            }
    } else {
        start + replacement.len()
    };
    editor.update(cx, |state, cx| {
        state.set_selected_range(range, cx);
        state.replace(replacement, window, cx);
    });
    let caret = if register.linewise {
        caret
    } else {
        motions::boundary(editor, caret, false, window, cx)
    };
    motions::normal_cursor(editor, caret, window, cx);
    Effect::None
}
