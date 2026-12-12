mod history;
mod markdown;
pub(super) mod paste_language;
mod selection;
mod text;

#[cfg(test)]
mod tests;

use gpui_kit::base::input::{self as input, EditorState, RopeExt as _};
use gpui_kit::{Action, App, Context, Entity, Focusable as _, Window};
use pinara_core::tr;

use super::PinaraWorkbench;

pub(crate) const MAX_SELECTIONS: usize = 4096;

macro_rules! edit_commands {
    ($($command:ident, $label:tt, $key:expr;)*) => {
        #[derive(Debug, Copy, Clone, PartialEq, Eq)]
        pub(super) enum EditCommand { $($command,)* }

        impl EditCommand {
            pub(super) const ALL: &[Self] = &[$(Self::$command,)*];

            pub(super) fn id(self) -> &'static str {
                match self { $(Self::$command => $label,)* }
            }

            pub(super) fn label(self) -> &'static str {
                match self { $(Self::$command => tr!($label),)* }
            }

            pub(super) fn key(self) -> Option<&'static str> {
                match self { $(Self::$command => $key,)* }
            }
        }
    };
}

edit_commands! {
    Undo, "editor.commands.undo", Some("ctrl-z");
    Redo, "editor.commands.redo", Some("ctrl-y");
    Cut, "editor.commands.cut", Some("ctrl-x");
    Copy, "editor.commands.copy", Some("ctrl-c");
    Paste, "editor.commands.paste", Some("ctrl-v");
    SelectAll, "editor.commands.select_all", Some("ctrl-a");
    ToggleLineComment, "editor.commands.line_comment", Some("ctrl-/");
    ToggleBlockComment, "editor.commands.block_comment", Some("ctrl-shift-/");
    DeleteLine, "editor.commands.delete_line", Some("ctrl-shift-k");
    DeleteToLineStart, "editor.commands.delete_to_start", None;
    DeleteToLineEnd, "editor.commands.delete_to_end", None;
    DeleteLeft, "editor.commands.delete_left", Some("backspace");
    DeleteRight, "editor.commands.delete_right", Some("delete");
    MoveLeft, "editor.commands.move_left", Some("left");
    MoveRight, "editor.commands.move_right", Some("right");
    MoveUp, "editor.commands.move_up", Some("up");
    MoveDown, "editor.commands.move_down", Some("down");
    MoveHome, "editor.commands.move_home", Some("home");
    MoveEnd, "editor.commands.move_end", Some("end");
    MoveToLineStart, "editor.commands.logical_start", None;
    MoveToLineEnd, "editor.commands.logical_end", None;
    PreviousParagraph, "editor.commands.previous_paragraph", Some("ctrl-up");
    NextParagraph, "editor.commands.next_paragraph", Some("ctrl-down");
    SelectPreviousParagraph, "editor.commands.select_previous_paragraph", Some("ctrl-shift-up");
    SelectNextParagraph, "editor.commands.select_next_paragraph", Some("ctrl-shift-down");
    CutToLineEnd, "editor.commands.cut_to_end", None;
    TransposeCharacters, "editor.commands.transpose", None;
    InsertLineBreak, "editor.commands.line_break", None;
    InsertLineAbove, "editor.commands.insert_above", Some("ctrl-shift-enter");
    InsertLineBelow, "editor.commands.insert_below", Some("ctrl-enter");
    CenterCursor, "editor.commands.center_cursor", Some("ctrl-l");
    Indent, "editor.commands.indent", Some("ctrl-]");
    Outdent, "editor.commands.outdent", Some("ctrl-[");
    MoveLinesUp, "editor.commands.lines_up", Some("alt-up");
    MoveLinesDown, "editor.commands.lines_down", Some("alt-down");
    CopyLinesUp, "editor.commands.copy_up", Some("alt-shift-up");
    CopyLinesDown, "editor.commands.copy_down", Some("alt-shift-down");
    JoinLines, "editor.commands.join_lines", Some("ctrl-shift-j");
    ExpandSelection, "editor.commands.expand_selection", Some("alt-shift-right");
    ShrinkSelection, "editor.commands.shrink_selection", Some("alt-shift-left");
    AddCursorAbove, "editor.commands.cursor_above", Some("ctrl-alt-up");
    AddCursorBelow, "editor.commands.cursor_below", Some("ctrl-alt-down");
    SelectNextOccurrence, "editor.commands.next_occurrence", Some("ctrl-d");
    SkipOccurrence, "editor.commands.skip_occurrence", Some("ctrl-k ctrl-d");
    SelectAllOccurrences, "editor.commands.all_occurrences", Some("ctrl-shift-l");
    RemoveSecondaryCursors, "editor.commands.single_cursor", None;
    CursorsAtLineEnds, "editor.commands.line_end_cursors", Some("alt-shift-i");
    CursorUndo, "editor.commands.cursor_undo", Some("ctrl-u");
    CursorRedo, "editor.commands.cursor_redo", Some("ctrl-alt-shift-u");
    ColumnSelectUp, "editor.commands.column_up", Some("ctrl-alt-shift-up");
    ColumnSelectDown, "editor.commands.column_down", Some("ctrl-alt-shift-down");
    ColumnSelectLeft, "editor.commands.column_left", Some("ctrl-alt-shift-left");
    ColumnSelectRight, "editor.commands.column_right", Some("ctrl-alt-shift-right");
    JumpToBracket, "editor.commands.match_bracket", Some("ctrl-shift-\\");
    Uppercase, "editor.commands.uppercase", None;
    Lowercase, "editor.commands.lowercase", None;
    Titlecase, "editor.commands.titlecase", None;
    SortLinesAscending, "editor.commands.sort_ascending", None;
    SortLinesDescending, "editor.commands.sort_descending", None;
    TrimTrailingWhitespace, "editor.commands.trim_trailing", None;
    DecodeUnicodeEscapes, "editor.commands.decode_unicode", None;
    EncodeUnicodeEscapes, "editor.commands.encode_unicode", None;
    PrettyJson, "editor.commands.pretty_json", None;
    CompactJson, "editor.commands.compact_json", None;
    UseSpaces, "editor.commands.use_spaces", None;
    UseTabs, "editor.commands.use_tabs", None;
    IndentationToSpaces, "editor.commands.convert_spaces", None;
    IndentationToTabs, "editor.commands.convert_tabs", None;
    DetectIndentation, "editor.commands.detect_indent", None;
    Fold, "editor.commands.fold", Some("ctrl-shift-[");
    Unfold, "editor.commands.unfold", Some("ctrl-shift-]");
    ToggleFold, "editor.commands.toggle_fold", None;
    FoldRecursively, "editor.commands.fold_recursive", None;
    UnfoldRecursively, "editor.commands.unfold_recursive", None;
    FoldAll, "editor.commands.fold_all", Some("ctrl-k ctrl-0");
    UnfoldAll, "editor.commands.unfold_all", Some("ctrl-k ctrl-j");
    FoldLevel1, "editor.commands.fold_level_1", Some("ctrl-k ctrl-1");
    FoldLevel2, "editor.commands.fold_level_2", Some("ctrl-k ctrl-2");
    FoldLevel3, "editor.commands.fold_level_3", Some("ctrl-k ctrl-3");
    FoldLevel4, "editor.commands.fold_level_4", Some("ctrl-k ctrl-4");
    FoldLevel5, "editor.commands.fold_level_5", Some("ctrl-k ctrl-5");
    FoldLevel6, "editor.commands.fold_level_6", Some("ctrl-k ctrl-6");
    FoldLevel7, "editor.commands.fold_level_7", Some("ctrl-k ctrl-7");
    MarkdownHeading1, "editor.commands.markdown_heading_1", None;
    MarkdownHeading2, "editor.commands.markdown_heading_2", None;
    MarkdownHeading3, "editor.commands.markdown_heading_3", None;
    MarkdownHeading4, "editor.commands.markdown_heading_4", None;
    MarkdownHeading5, "editor.commands.markdown_heading_5", None;
    MarkdownHeading6, "editor.commands.markdown_heading_6", None;
    MarkdownParagraph, "editor.commands.markdown_paragraph", None;
    MarkdownBold, "editor.commands.markdown_bold", None;
    MarkdownItalic, "editor.commands.markdown_italic", None;
    MarkdownStrikethrough, "editor.commands.markdown_strikethrough", None;
    MarkdownHighlight, "editor.commands.markdown_highlight", None;
    MarkdownInlineCode, "editor.commands.markdown_inline_code", None;
    MarkdownQuote, "editor.commands.markdown_quote", None;
    MarkdownOrderedList, "editor.commands.markdown_ordered_list", None;
    MarkdownUnorderedList, "editor.commands.markdown_unordered_list", None;
    MarkdownTaskList, "editor.commands.markdown_task_list", None;
    MarkdownCodeBlock, "editor.commands.markdown_code_block", None;
    MarkdownMathBlock, "editor.commands.markdown_math_block", None;
    MarkdownLink, "editor.commands.markdown_link", None;
    MarkdownTable, "editor.commands.markdown_table", None;
    MarkdownImage, "editor.commands.markdown_image", None;
}

/// Install before opening tabs so cursor history includes mouse and native key movement.
pub(super) fn init(cx: &mut App) {
    history::init(cx);
}

impl EditCommand {
    pub(super) fn is_markdown(self) -> bool {
        markdown::is_command(self)
    }

    pub(super) fn native_action(self) -> Option<Box<dyn Action>> {
        Some(match self {
            Self::Undo => Box::new(input::Undo),
            Self::Redo => Box::new(input::Redo),
            Self::Cut => Box::new(input::Cut),
            Self::Copy => Box::new(input::Copy),
            Self::Paste => Box::new(input::Paste),
            Self::SelectAll => Box::new(input::SelectAll),
            Self::DeleteLeft => Box::new(input::Backspace),
            Self::DeleteRight => Box::new(input::Delete),
            Self::DeleteToLineStart => Box::new(input::DeleteToBeginningOfLine),
            Self::DeleteToLineEnd => Box::new(input::DeleteToEndOfLine),
            Self::MoveLeft => Box::new(input::MoveLeft),
            Self::MoveRight => Box::new(input::MoveRight),
            Self::MoveUp => Box::new(input::MoveUp),
            Self::MoveDown => Box::new(input::MoveDown),
            Self::MoveHome => Box::new(input::MoveHome),
            Self::MoveEnd => Box::new(input::MoveEnd),
            Self::Indent => Box::new(input::Indent),
            Self::Outdent => Box::new(input::Outdent),
            Self::AddCursorAbove => Box::new(input::AddCursorAbove),
            Self::AddCursorBelow => Box::new(input::AddCursorBelow),
            _ => return None,
        })
    }

    fn changes_text(self) -> bool {
        self.is_markdown()
            || matches!(
                self,
                Self::Undo
                    | Self::Redo
                    | Self::Cut
                    | Self::Paste
                    | Self::ToggleLineComment
                    | Self::ToggleBlockComment
                    | Self::DeleteLine
                    | Self::DeleteToLineStart
                    | Self::DeleteToLineEnd
                    | Self::DeleteLeft
                    | Self::DeleteRight
                    | Self::CutToLineEnd
                    | Self::TransposeCharacters
                    | Self::InsertLineBreak
                    | Self::InsertLineAbove
                    | Self::InsertLineBelow
                    | Self::Indent
                    | Self::Outdent
                    | Self::MoveLinesUp
                    | Self::MoveLinesDown
                    | Self::CopyLinesUp
                    | Self::CopyLinesDown
                    | Self::JoinLines
                    | Self::Uppercase
                    | Self::Lowercase
                    | Self::Titlecase
                    | Self::SortLinesAscending
                    | Self::SortLinesDescending
                    | Self::TrimTrailingWhitespace
                    | Self::DecodeUnicodeEscapes
                    | Self::EncodeUnicodeEscapes
                    | Self::PrettyJson
                    | Self::CompactJson
                    | Self::IndentationToSpaces
                    | Self::IndentationToTabs
            )
    }

    pub(super) fn run(
        self,
        wb: &mut PinaraWorkbench,
        window: &mut Window,
        cx: &mut Context<PinaraWorkbench>,
    ) {
        let Some(tab) = wb.active_tab() else { return };
        let editor = tab.editor.entity().clone();
        let readonly = tab.is_readonly() || !editor.read(cx).is_editable();
        if self.is_markdown() && tab.editor.language_id() != "markdown" {
            wb.report_warning(tr!("editor.commands.markdown_only").to_string());
            cx.notify();
            return;
        }
        if editor.read(cx).is_composing() {
            wb.report_warning(tr!("editor.commands.composing").to_string());
            cx.notify();
            return;
        }
        if self.changes_text() && readonly {
            wb.report_warning(tr!("editor.commands.readonly").to_string());
            cx.notify();
            return;
        }
        history::track(&editor, cx);
        editor.update(cx, |state, cx| state.focus(window, cx));
        if let Some(action) = self.native_action() {
            window.dispatch_action(action, cx);
            return;
        }
        let doc_id = tab.meta.id;
        let tab_width = tab.editor.tab_width();
        match self {
            Self::UseSpaces | Self::UseTabs => {
                wb.set_tab_indentation(doc_id, tab_width, self == Self::UseSpaces, cx);
                return;
            }
            Self::DetectIndentation => {
                if let Some((width, spaces)) =
                    text::detect_indentation(&editor.read(cx).text().to_string())
                {
                    wb.set_tab_indentation(doc_id, width, spaces, cx);
                } else {
                    wb.report_warning(tr!("editor.commands.indent_unknown").to_string());
                    cx.notify();
                }
                return;
            }
            Self::CenterCursor => {
                editor.update(cx, |state, cx| {
                    if let Some(geometry) = state.prepaint_caret_geometry() {
                        let middle = geometry.input_bounds().center().y;
                        let delta = middle - geometry.cursor_bounds().center().y;
                        state.scroll_by_y_f64(f64::from(f32::from(delta)), cx);
                    }
                });
                return;
            }
            _ => {}
        }
        if self.run_folding(&editor, cx) {
            return;
        }
        match selection::run(self, &editor, tab_width as usize, cx) {
            Ok(true) => return,
            Ok(false) => {}
            Err(selection::SelectionLimit) => {
                wb.report_warning(tr!(
                    "editor.commands.selection_limit",
                    limit = MAX_SELECTIONS
                ));
                cx.notify();
                return;
            }
        }
        let selections = editor.read(cx).selections();
        let source = editor.read(cx).text().to_string();
        let language = tab.editor.language_id();
        let result = if self.is_markdown() {
            markdown::plan(self, &source, &selections)
        } else if self == Self::TransposeCharacters {
            transpose(&editor, &source, &selections, window, cx)
        } else {
            text::plan(self, &source, &selections, language, tab_width as usize)
        };
        match result {
            Ok(plan) => {
                if let Some(copy) = &plan.clipboard {
                    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(copy.clone()));
                }
                if !plan.edits.is_empty() {
                    tab.editor
                        .with_prediction_suppressed(|| apply(&editor, plan, window, cx));
                    if matches!(self, Self::IndentationToSpaces | Self::IndentationToTabs) {
                        wb.set_tab_indentation(
                            doc_id,
                            tab_width,
                            self == Self::IndentationToSpaces,
                            cx,
                        );
                    }
                }
            }
            Err(error) => {
                wb.report_warning(error.message());
                cx.notify();
            }
        }
    }

    fn run_folding(self, editor: &Entity<EditorState>, cx: &mut App) -> bool {
        use EditCommand::*;
        let level = match self {
            FoldLevel1 => Some(1),
            FoldLevel2 => Some(2),
            FoldLevel3 => Some(3),
            FoldLevel4 => Some(4),
            FoldLevel5 => Some(5),
            FoldLevel6 => Some(6),
            FoldLevel7 => Some(7),
            _ => None,
        };
        if let Some(level) = level {
            editor.update(cx, |state, cx| state.fold_at_level(level, cx));
            return true;
        }
        if !matches!(
            self,
            Fold | Unfold | ToggleFold | FoldRecursively | UnfoldRecursively | FoldAll | UnfoldAll
        ) {
            return false;
        }
        editor.update(cx, |state, cx| {
            if self == FoldAll {
                state.fold_all(cx);
                return;
            }
            if self == UnfoldAll {
                state.unfold_all(cx);
                return;
            }
            let rows: Vec<_> = state
                .selections()
                .iter()
                .map(|(range, reversed)| {
                    state
                        .text()
                        .offset_to_point(if *reversed { range.start } else { range.end })
                        .row
                })
                .collect();
            let candidates = state.fold_candidates().to_vec();
            let mut folds = Vec::new();
            for row in rows {
                let candidate = candidates
                    .iter()
                    .filter(|fold| fold.start_line <= row && row <= fold.end_line)
                    .min_by_key(|fold| fold.end_line - fold.start_line);
                let Some(candidate) = candidate else { continue };
                let folded = match self {
                    Unfold | UnfoldRecursively => false,
                    ToggleFold => !state.display_map().is_folded_at(candidate.start_line),
                    _ => true,
                };
                folds.push((candidate.start_line, folded));
                if matches!(self, FoldRecursively | UnfoldRecursively) {
                    folds.extend(
                        candidates
                            .iter()
                            .filter(|fold| {
                                fold.start_line > candidate.start_line
                                    && fold.end_line <= candidate.end_line
                            })
                            .map(|fold| (fold.start_line, folded)),
                    );
                }
            }
            folds.sort_unstable();
            folds.dedup();
            for (row, folded) in folds {
                state.set_folded(row, folded, cx);
            }
        });
        true
    }
}

fn apply(editor: &Entity<EditorState>, plan: text::EditPlan, window: &mut Window, cx: &mut App) {
    let source = editor.read(cx).text().clone();
    let before = editor.read(cx).selections();
    let Some((range, replacement)) = text::combine_edits(&source.to_string(), &plan.edits) else {
        return;
    };
    let after = plan
        .selections
        .unwrap_or_else(|| text::map_selections(&before, &plan.edits));
    editor.update(cx, |state, cx| {
        // The locked public API makes a single replacement an atomic undo step.
        state.set_selected_range(range, cx);
        state.replace(replacement, window, cx);
        state.set_selections(after.clone(), cx);
    });
    history::record_edit(editor, source, before, after, cx);
}

fn transpose(
    editor: &Entity<EditorState>,
    source: &str,
    selections: &text::Selections,
    window: &mut Window,
    cx: &mut App,
) -> Result<text::EditPlan, text::EditError> {
    let focus = editor.read(cx).focus_handle(cx);
    let rope = editor.read(cx).text().clone();
    let mut edits = Vec::new();
    let mut after = selections.clone();
    for (index, (selection, _)) in selections.iter().enumerate() {
        if !selection.is_empty() {
            continue;
        }
        let cursor = selection.start;
        let row = rope.offset_to_point(cursor).row;
        let start_of_line = rope.line_start_offset(row);
        let mut end_of_line = rope.line_end_offset(row);
        if end_of_line > start_of_line && source.as_bytes()[end_of_line - 1] == b'\r' {
            end_of_line -= 1;
        }
        if cursor <= start_of_line {
            continue;
        }
        editor.update(cx, |state, cx| state.set_selected_range(cursor..cursor, cx));
        // Native movement supplies the same grapheme boundaries as ordinary editing.
        focus.dispatch_action(&input::MoveLeft, window, cx);
        let previous = editor.read(cx).cursor();
        let (start, middle, end) = if cursor == end_of_line {
            focus.dispatch_action(&input::MoveLeft, window, cx);
            (editor.read(cx).cursor(), previous, cursor)
        } else {
            editor.update(cx, |state, cx| state.set_selected_range(cursor..cursor, cx));
            focus.dispatch_action(&input::MoveRight, window, cx);
            (previous, cursor, editor.read(cx).cursor())
        };
        if start < middle && middle < end && start >= start_of_line && end <= end_of_line {
            edits.push(text::Edit::new(
                start..end,
                format!("{}{}", &source[middle..end], &source[start..middle]),
            ));
            after[index] = (end..end, false);
        }
    }
    editor.update(cx, |state, cx| state.set_selections(selections.clone(), cx));
    text::normalize_edits(source, &mut edits)?;
    Ok(text::EditPlan {
        edits,
        selections: Some(after),
        clipboard: None,
    })
}
