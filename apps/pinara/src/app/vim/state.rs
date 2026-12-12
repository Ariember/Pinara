use std::ops::Range;

use gpui_kit::base::input::{EditorState, RopeExt as _};
use gpui_kit::{App, Entity, EntityId, Focusable as _, Keystroke, KeystrokeEvent, Window};
use pinara_core::{VimClipboard, tr};

use super::super::edit_commands::EditCommand;
use super::{
    clipboard, editing,
    motions::{self, Motion, select},
};

const MAX_COUNT: usize = 9999;

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    #[default]
    Normal,
    Insert,
    Visual,
    VisualLine,
    Command,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Operator {
    Delete,
    Yank,
    Change,
}

#[derive(Default)]
pub(super) struct Register {
    pub text: String,
    pub linewise: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Effect {
    None,
    Edit(EditCommand),
    Save,
    Close,
    Find,
    NextMatch,
    PreviousMatch,
    ReadOnly,
    Unsupported,
    CountLimit,
}

#[derive(Default)]
pub(super) struct Session {
    pub mode: Mode,
    count: usize,
    operator: Option<(Operator, usize)>,
    g: bool,
    command: String,
    visual: Option<(usize, usize)>,
    register: Register,
    pub clipboard: VimClipboard,
    awaiting_register: bool,
    system_register: Option<char>,
    pub(super) editor: Option<EntityId>,
    expected: Option<Vec<(Range<usize>, bool)>>,
}

impl Session {
    pub fn finish_native_edit(
        &mut self,
        editor: &Entity<EditorState>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.cancel_pending();
        self.mode = Mode::Normal;
        self.visual = None;
        let start = editor.read(cx).selected_range().start;
        motions::normal_cursor(editor, start, window, cx);
        self.expected = Some(editor.read(cx).selections());
    }

    pub fn cancel_pending(&mut self) {
        self.count = 0;
        self.operator = None;
        self.g = false;
        self.awaiting_register = false;
        self.system_register = None;
        self.command.clear();
        if self.mode == Mode::Command {
            self.mode = Mode::Normal;
        }
    }

    pub fn reset_context(&mut self) {
        self.cancel_pending();
        self.mode = Mode::Normal;
        self.visual = None;
        self.expected = None;
        self.editor = None;
    }

    pub fn label(&self) -> &'static str {
        match self.mode {
            Mode::Normal => tr!("editor.vim.normal"),
            Mode::Insert => tr!("editor.vim.insert"),
            Mode::Visual => tr!("editor.vim.visual"),
            Mode::VisualLine => tr!("editor.vim.visual_line"),
            Mode::Command => tr!("editor.vim.command"),
        }
    }

    pub fn pending_label(&self) -> String {
        if self.mode == Mode::Command {
            return format!("  :{}", self.command);
        }
        let mut pending = String::new();
        if self.awaiting_register || self.system_register.is_some() {
            pending.push('"');
            if let Some(register) = self.system_register {
                pending.push(register);
            }
        }
        if let Some((operator, count)) = self.operator {
            if count > 1 {
                pending.push_str(&count.to_string());
            }
            pending.push(match operator {
                Operator::Delete => 'd',
                Operator::Yank => 'y',
                Operator::Change => 'c',
            });
        }
        if self.count > 0 {
            pending.push_str(&self.count.to_string());
        }
        if self.g {
            pending.push('g');
        }
        if pending.is_empty() {
            pending
        } else {
            format!("  {pending}")
        }
    }

    pub fn intercept(
        &mut self,
        event: &KeystrokeEvent,
        editor: &Entity<EditorState>,
        readonly: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Effect> {
        let state = editor.read(cx);
        if window.focused(cx).as_ref() != Some(&state.focus_handle(cx))
            || !state.focus_handle(cx).is_rendered(window)
        {
            self.cancel_pending();
            return None;
        }
        if self.editor != Some(editor.entity_id()) {
            self.reset_context();
            self.editor = Some(editor.entity_id());
        }
        if state.is_composing()
            || state.completion_menu_state().open
            || state.code_action_menu_state().open
        {
            self.cancel_pending();
            return None;
        }
        let readonly = readonly || !state.is_editable();
        let selected = state.selections();
        if self
            .expected
            .as_ref()
            .is_some_and(|expected| expected != &selected)
        {
            self.cancel_pending();
            self.visual = None;
            if matches!(self.mode, Mode::Visual | Mode::VisualLine) {
                self.mode = Mode::Normal;
            }
        }
        let effect = self.key(&event.keystroke, editor, readonly, window, cx);
        self.expected = Some(editor.read(cx).selections());
        effect
    }

    fn key(
        &mut self,
        key: &Keystroke,
        editor: &Entity<EditorState>,
        readonly: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Effect> {
        let modifiers = key.modifiers;
        if (modifiers.shift && key.key.len() != 1)
            || modifiers.alt
            || modifiers.platform
            || modifiers.function
            || (modifiers.control
                && !(key.key == "r" && !modifiers.shift && self.mode == Mode::Normal))
        {
            self.cancel_pending();
            return None;
        }
        if key.key == "escape" {
            self.cancel_pending();
            let cursor = self
                .visual
                .map_or(editor.read(cx).cursor(), |(_, head)| head);
            if self.mode == Mode::Insert {
                let line = motions::line_bounds(editor.read(cx).text(), cursor);
                let cursor = if cursor > line.start {
                    motions::boundary(editor, cursor, false, window, cx)
                } else {
                    cursor
                };
                motions::normal_cursor(editor, cursor, window, cx);
            } else {
                motions::normal_cursor(editor, cursor, window, cx);
            }
            self.mode = Mode::Normal;
            self.visual = None;
            return Some(Effect::None);
        }
        if self.mode == Mode::Insert {
            if readonly
                && (key.key.chars().count() == 1
                    || matches!(
                        key.key.as_str(),
                        "space" | "enter" | "tab" | "backspace" | "delete"
                    ))
            {
                return Some(Effect::ReadOnly);
            }
            return None;
        }
        if modifiers.control {
            self.cancel_pending();
            return Some(if readonly {
                Effect::ReadOnly
            } else {
                Effect::Edit(EditCommand::Redo)
            });
        }
        let key = typed_key(key);
        if self.mode == Mode::Command {
            return Some(match key.as_str() {
                "enter" => {
                    let effect = match self.command.trim() {
                        "w" => Effect::Save,
                        "q" => Effect::Close,
                        _ => Effect::Unsupported,
                    };
                    self.cancel_pending();
                    self.mode = Mode::Normal;
                    effect
                }
                "backspace" => {
                    if self.command.pop().is_none() {
                        self.mode = Mode::Normal;
                    }
                    Effect::None
                }
                _ if key.len() == 1 && key.is_ascii() && self.command.len() < 64 => {
                    self.command.push_str(&key);
                    Effect::None
                }
                _ => Effect::None,
            });
        }
        if self.awaiting_register {
            self.awaiting_register = false;
            return Some(match key.as_str() {
                "+" | "*" => {
                    self.system_register = key.chars().next();
                    Effect::None
                }
                _ => {
                    self.cancel_pending();
                    Effect::Unsupported
                }
            });
        }
        if key == "\"" && self.operator.is_none() && !self.g {
            self.system_register = None;
            self.awaiting_register = true;
            return Some(Effect::None);
        }
        if key.len() == 1 && key.as_bytes()[0].is_ascii_digit() && (key != "0" || self.count != 0) {
            let count = self.count * 10 + usize::from(key.as_bytes()[0] - b'0');
            if count > MAX_COUNT {
                self.count = MAX_COUNT + 1;
                return Some(Effect::CountLimit);
            }
            self.count = count;
            return Some(Effect::None);
        }
        let explicit = self.count != 0 || self.operator.is_some_and(|(_, count)| count != 1);
        let count = self.count.max(1);
        self.count = 0;
        let count = count * self.operator.map_or(1, |(_, count)| count);
        if count > MAX_COUNT {
            self.cancel_pending();
            return Some(Effect::CountLimit);
        }
        if key == "g" && !self.g {
            self.g = true;
            self.count = if explicit { count } else { 0 };
            // Keep the operator's multiplier from being applied twice on the second g.
            if let Some((operator, _)) = self.operator {
                self.operator = Some((operator, 1));
            }
            return Some(Effect::None);
        }
        let motion = if self.g {
            self.g = false;
            if key == "g" {
                Some(Motion::FirstLine)
            } else {
                self.cancel_pending();
                return Some(Effect::Unsupported);
            }
        } else {
            match key.as_str() {
                "h" | "left" => Some(Motion::Left),
                "l" | "right" => Some(Motion::Right),
                "k" | "up" => Some(Motion::Up),
                "j" | "down" => Some(Motion::Down),
                "w" => Some(Motion::Word),
                "b" => Some(Motion::BackWord),
                "e" => Some(Motion::WordEnd),
                "0" | "home" => Some(Motion::LineStart),
                "^" => Some(Motion::FirstText),
                "$" | "end" => Some(Motion::LineEnd),
                "G" => Some(Motion::LastLine),
                _ => None,
            }
        };
        if let Some(motion) = motion {
            if readonly
                && self
                    .operator
                    .is_some_and(|(operator, _)| operator != Operator::Yank)
            {
                self.cancel_pending();
                return Some(Effect::ReadOnly);
            }
            return Some(self.move_or_operate(editor, motion, count, explicit, window, cx));
        }
        if let Some(operator) = match key.as_str() {
            "d" => Some(Operator::Delete),
            "y" => Some(Operator::Yank),
            "c" => Some(Operator::Change),
            _ => None,
        } {
            if readonly && operator != Operator::Yank {
                self.cancel_pending();
                return Some(Effect::ReadOnly);
            }
            if self.visual.is_some() {
                let range = editor.read(cx).selected_range();
                self.apply_operator(
                    editor,
                    range,
                    self.mode == Mode::VisualLine,
                    operator,
                    window,
                    cx,
                );
            } else if self
                .operator
                .is_some_and(|(pending, _)| pending == operator)
            {
                let text = editor.read(cx).text();
                let cursor = editor.read(cx).cursor();
                let row = text.offset_to_point(cursor).row;
                let last = text.line_start_offset((row + count - 1).min(text.lines_len() - 1));
                let range = motions::lines(text, cursor, last);
                self.apply_operator(editor, range, true, operator, window, cx);
            } else if self.operator.is_some() {
                self.cancel_pending();
                return Some(Effect::Unsupported);
            } else {
                self.operator = Some((operator, count));
            }
            return Some(Effect::None);
        }
        if self.operator.take().is_some() {
            self.cancel_pending();
            return Some(Effect::Unsupported);
        }
        if self.visual.is_some()
            && matches!(
                key.as_str(),
                "i" | "a" | "I" | "A" | "o" | "O" | "D" | "C" | "Y" | "u"
            )
        {
            self.cancel_pending();
            return Some(Effect::Unsupported);
        }
        let cursor = self
            .visual
            .map_or(editor.read(cx).cursor(), |(_, head)| head);
        let writable = matches!(
            key.as_str(),
            "i" | "a" | "I" | "A" | "o" | "O" | "p" | "P" | "x" | "D" | "C" | "u"
        );
        if readonly && writable {
            self.cancel_pending();
            return Some(Effect::ReadOnly);
        }
        let effect = match key.as_str() {
            "i" | "a" | "I" | "A" | "o" | "O" => {
                let at = match key.as_str() {
                    "a" => motions::boundary(editor, cursor, true, window, cx)
                        .min(motions::line_bounds(editor.read(cx).text(), cursor).end),
                    "I" => motions::first_text(editor.read(cx).text(), cursor),
                    "A" => motions::line_bounds(editor.read(cx).text(), cursor).end,
                    _ => cursor,
                };
                select(editor, at..at, cx);
                self.visual = None;
                self.mode = Mode::Insert;
                match key.as_str() {
                    "o" => Effect::Edit(EditCommand::InsertLineBelow),
                    "O" => Effect::Edit(EditCommand::InsertLineAbove),
                    _ => Effect::None,
                }
            }
            "v" | "V" => {
                let mode = if key == "v" {
                    Mode::Visual
                } else {
                    Mode::VisualLine
                };
                if self.mode == mode {
                    self.mode = Mode::Normal;
                    self.visual = None;
                    select(editor, cursor..cursor, cx);
                } else {
                    let anchor = self.visual.map_or(cursor, |(anchor, _)| anchor);
                    self.mode = mode;
                    self.visual = Some((anchor, cursor));
                    self.show_visual(editor, window, cx);
                }
                Effect::None
            }
            "x" => {
                let range = if self.visual.is_some() {
                    editor.read(cx).selected_range()
                } else {
                    let end =
                        motions::target(editor, cursor, Motion::Right, count, true, window, cx);
                    cursor..end
                };
                self.apply_operator(
                    editor,
                    range,
                    self.mode == Mode::VisualLine,
                    Operator::Delete,
                    window,
                    cx,
                );
                Effect::None
            }
            "D" | "C" => {
                self.operator = Some((
                    if key == "D" {
                        Operator::Delete
                    } else {
                        Operator::Change
                    },
                    1,
                ));
                self.move_or_operate(editor, Motion::LineEnd, count, true, window, cx)
            }
            "Y" => {
                let text = editor.read(cx).text();
                let row = text.offset_to_point(cursor).row;
                let last = text.line_start_offset((row + count - 1).min(text.lines_len() - 1));
                let range = motions::lines(text, cursor, last);
                self.apply_operator(editor, range, true, Operator::Yank, window, cx);
                Effect::None
            }
            "p" | "P" => {
                let system =
                    if self.system_register.is_some() || self.clipboard == VimClipboard::Always {
                        Some(clipboard::read(cx).unwrap_or_default())
                    } else {
                        None
                    };
                let register = system.as_ref().unwrap_or(&self.register);
                if register.text.is_empty() {
                    self.cancel_pending();
                    return Some(Effect::None);
                }
                let selected = self.visual.map(|_| editor.read(cx).selected_range());
                let effect =
                    editing::paste(editor, register, key == "P", count, selected, window, cx);
                self.visual = None;
                self.mode = Mode::Normal;
                effect
            }
            "u" => Effect::Edit(EditCommand::Undo),
            ":" => {
                self.visual = None;
                self.mode = Mode::Command;
                self.command.clear();
                Effect::None
            }
            "/" => {
                self.visual = None;
                self.mode = Mode::Normal;
                Effect::Find
            }
            "n" => Effect::NextMatch,
            "N" => Effect::PreviousMatch,
            // Unimplemented text keys must never leak into the normal-mode document.
            _ if key.chars().count() == 1
                || matches!(
                    key.as_str(),
                    "enter" | "backspace" | "delete" | "tab" | "space"
                ) =>
            {
                Effect::Unsupported
            }
            _ => {
                self.cancel_pending();
                return None;
            }
        };
        self.system_register = None;
        Some(effect)
    }

    fn move_or_operate(
        &mut self,
        editor: &Entity<EditorState>,
        mut motion: Motion,
        count: usize,
        explicit: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Effect {
        let operator = self.operator.take().map(|(operator, _)| operator);
        let start = self
            .visual
            .map_or(editor.read(cx).cursor(), |(_, head)| head);
        let change_word = operator == Some(Operator::Change)
            && motion == Motion::Word
            && editor
                .read(cx)
                .text()
                .char_at(start)
                .is_some_and(|c| !c.is_whitespace());
        let mut target = if change_word {
            select(editor, start..start, cx);
            let end = motions::native(editor, &gpui_kit::base::input::MoveToNextWord, window, cx);
            let end = motions::boundary(editor, end, false, window, cx);
            motion = Motion::WordEnd;
            if count > 1 {
                motions::target(editor, end, motion, count - 1, true, window, cx)
            } else {
                end
            }
        } else {
            motions::target(editor, start, motion, count, explicit, window, cx)
        };
        if let Some(operator) = operator {
            let linewise = matches!(
                motion,
                Motion::Up | Motion::Down | Motion::FirstLine | Motion::LastLine
            );
            let range = if linewise {
                motions::lines(editor.read(cx).text(), start, target)
            } else {
                if motion == Motion::WordEnd {
                    target = motions::boundary(editor, target, true, window, cx);
                }
                start.min(target)..start.max(target)
            };
            self.apply_operator(editor, range, linewise, operator, window, cx);
            if operator == Operator::Yank {
                select(editor, start..start, cx);
            }
        } else {
            self.system_register = None;
            target = motions::normal_cursor(editor, target, window, cx);
            if let Some((anchor, _)) = self.visual {
                self.visual = Some((anchor, target));
                self.show_visual(editor, window, cx);
            }
        }
        Effect::None
    }

    fn show_visual(&self, editor: &Entity<EditorState>, window: &mut Window, cx: &mut App) {
        let Some((anchor, head)) = self.visual else {
            return;
        };
        let range = if self.mode == Mode::VisualLine {
            motions::lines(editor.read(cx).text(), anchor, head)
        } else {
            let end = motions::boundary(editor, anchor.max(head), true, window, cx);
            anchor.min(head)..end
        };
        editor.update(cx, |state, cx| {
            state.set_selected_range_with_direction(range, head < anchor, cx)
        });
    }

    fn apply_operator(
        &mut self,
        editor: &Entity<EditorState>,
        range: Range<usize>,
        linewise: bool,
        operator: Operator,
        window: &mut Window,
        cx: &mut App,
    ) {
        let publish = self.system_register.is_some()
            || self.clipboard == VimClipboard::Always
            || (self.clipboard == VimClipboard::Yank && operator == Operator::Yank);
        self.cancel_pending();
        let copied = editing::operate(
            editor,
            range,
            linewise,
            operator,
            &mut self.register,
            window,
            cx,
        );
        if copied && publish {
            clipboard::write(&self.register, cx);
        }
        self.visual = None;
        self.mode = if operator == Operator::Change {
            Mode::Insert
        } else {
            Mode::Normal
        };
    }
}

fn typed_key(key: &Keystroke) -> String {
    if key.modifiers.shift {
        match key.key.as_str() {
            ";" => return ":".into(),
            "4" => return "$".into(),
            "6" => return "^".into(),
            "'" => return "\"".into(),
            "=" => return "+".into(),
            "8" => return "*".into(),
            _ if key.key.len() == 1 => return key.key.to_ascii_uppercase(),
            _ => {}
        }
    }
    key.key.clone()
}
