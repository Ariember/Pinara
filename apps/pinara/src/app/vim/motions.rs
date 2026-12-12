use std::ops::Range;

use gpui_kit::base::input::{self, EditorState, Rope, RopeExt as _};
use gpui_kit::{Action, App, Entity, Focusable as _, Window};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Motion {
    Left,
    Right,
    Up,
    Down,
    Word,
    BackWord,
    WordEnd,
    LineStart,
    FirstText,
    LineEnd,
    FirstLine,
    LastLine,
}

pub(super) fn select(editor: &Entity<EditorState>, range: Range<usize>, cx: &mut App) {
    editor.update(cx, |state, cx| state.set_selected_range(range, cx));
}

pub(super) fn native(
    editor: &Entity<EditorState>,
    action: &dyn Action,
    window: &mut Window,
    cx: &mut App,
) -> usize {
    editor
        .read(cx)
        .focus_handle(cx)
        .dispatch_action(action, window, cx);
    editor.read(cx).cursor()
}

pub(super) fn boundary(
    editor: &Entity<EditorState>,
    offset: usize,
    forward: bool,
    window: &mut Window,
    cx: &mut App,
) -> usize {
    select(editor, offset..offset, cx);
    if forward {
        native(editor, &input::MoveRight, window, cx)
    } else {
        native(editor, &input::MoveLeft, window, cx)
    }
}

pub(super) fn line_bounds(text: &Rope, offset: usize) -> Range<usize> {
    let row = text.offset_to_point(offset).row;
    let start = text.line_start_offset(row);
    let mut end = text.line_end_offset(row);
    if end > start && text.char_at(end - 1) == Some('\r') {
        end -= 1;
    }
    start..end
}

pub(super) fn lines(text: &Rope, a: usize, b: usize) -> Range<usize> {
    let first = text.offset_to_point(a.min(b)).row;
    let last = text.offset_to_point(a.max(b)).row;
    text.line_start_offset(first)..if last + 1 < text.lines_len() {
        text.line_start_offset(last + 1)
    } else {
        text.len()
    }
}

pub(super) fn first_text(text: &Rope, offset: usize) -> usize {
    let line = line_bounds(text, offset);
    line.start
        + text
            .slice(line.clone())
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .map(char::len_utf8)
            .sum::<usize>()
}

pub(super) fn normal_cursor(
    editor: &Entity<EditorState>,
    offset: usize,
    window: &mut Window,
    cx: &mut App,
) -> usize {
    let line = line_bounds(editor.read(cx).text(), offset);
    let offset = offset.min(line.end);
    let offset = if offset == line.end && offset > line.start {
        boundary(editor, offset, false, window, cx)
    } else {
        offset
    };
    select(editor, offset..offset, cx);
    editor.read(cx).cursor()
}

pub(super) fn target(
    editor: &Entity<EditorState>,
    start: usize,
    motion: Motion,
    count: usize,
    explicit_count: bool,
    window: &mut Window,
    cx: &mut App,
) -> usize {
    let text = editor.read(cx).text().clone();
    select(editor, start..start, cx);
    let line = line_bounds(&text, start);
    let row = text.offset_to_point(start).row;
    match motion {
        Motion::LineStart => select(editor, line.start..line.start, cx),
        Motion::FirstText => {
            let pos = first_text(&text, start);
            select(editor, pos..pos, cx);
        }
        Motion::LineEnd => {
            let row = (row + count - 1).min(text.lines_len() - 1);
            let end = line_bounds(&text, text.line_start_offset(row)).end;
            select(editor, end..end, cx);
        }
        Motion::FirstLine | Motion::LastLine => {
            let row = if explicit_count {
                count - 1
            } else if motion == Motion::LastLine {
                text.lines_len() - 1
            } else {
                0
            };
            let pos = first_text(&text, text.line_start_offset(row.min(text.lines_len() - 1)));
            select(editor, pos..pos, cx);
        }
        Motion::Up | Motion::Down => {
            for _ in 0..count.min(text.lines_len()) {
                let before = editor.read(cx).cursor();
                let after = if motion == Motion::Up {
                    native(editor, &input::MoveUp, window, cx)
                } else {
                    native(editor, &input::MoveDown, window, cx)
                };
                if before == after {
                    break;
                }
            }
        }
        Motion::Left | Motion::Right => {
            for _ in 0..count.min(text.len()) {
                let before = editor.read(cx).cursor();
                let next = boundary(editor, before, motion == Motion::Right, window, cx);
                let next = next.clamp(line.start, line.end);
                select(editor, next..next, cx);
                if before == next {
                    break;
                }
            }
        }
        Motion::Word | Motion::BackWord | Motion::WordEnd => {
            for _ in 0..count.min(text.len()) {
                let before = editor.read(cx).cursor();
                let mut pos = before;
                match motion {
                    Motion::BackWord => {
                        pos = native(editor, &input::MoveToPreviousWord, window, cx);
                    }
                    Motion::Word => {
                        if text.char_at(pos).is_some_and(|c| !c.is_whitespace()) {
                            pos = native(editor, &input::MoveToNextWord, window, cx);
                        }
                        pos += text
                            .chars_at(pos)
                            .take_while(|c| c.is_whitespace())
                            .map(char::len_utf8)
                            .sum::<usize>();
                    }
                    Motion::WordEnd => {
                        boundary(editor, pos, true, window, cx);
                        let end = native(editor, &input::MoveToNextWord, window, cx);
                        pos = boundary(editor, end, false, window, cx);
                    }
                    _ => unreachable!(),
                }
                select(editor, pos..pos, cx);
                if pos == before {
                    break;
                }
            }
        }
    }
    editor.read(cx).cursor()
}
