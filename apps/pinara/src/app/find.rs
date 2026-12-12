mod keyword;
mod lines;
mod lines_view;
mod query;

pub(crate) use keyword::KeywordHighlight;
pub(crate) use lines_view::render_matching_lines;

use std::ops::Range;

use gpui_kit::base::input::{
    InputEditsEvent, RangeDecoration, RangeDecorationCollection, RangeDecorationStyle, Rope,
};
use gpui_kit::component::input::EditorState;
use gpui_kit::{App, Context, Entity, KeyDownEvent, Subscription, Window};
use pinara_core::{ColumnUnit, DocumentId};

use super::PinaraWorkbench;
use crate::app::edit_commands::MAX_SELECTIONS;
use crate::panels::editor_bars::parse_goto_line_spec;
use query::{FindOptions, FindQuery, match_at_or_after, navigation_index, track_selection};

#[derive(Default)]
pub(crate) struct FindState {
    pub whole_word: bool,
    pub regular_expression: bool,
    pub in_selection: bool,
    pub selection: Option<Range<usize>>,
    pub matches: Vec<Range<usize>>,
    pub current: Option<usize>,
    pub(crate) lines: lines::MatchingLines,
    document: Option<DocumentId>,
    editor: Option<Entity<EditorState>>,
    source: Option<Rope>,
    query: FindQuery,
    match_error: Option<String>,
    decorations: Option<RangeDecorationCollection>,
    pending_navigation: Option<(usize, bool)>,
    _edits: Option<Subscription>,
    _observe: Option<Subscription>,
}

impl FindState {
    pub fn error(&self) -> Option<&str> {
        self.query.error.as_deref().or(self.match_error.as_deref())
    }

    pub fn too_many_matches(&self) -> bool {
        self.match_error.is_some()
    }

    fn release(&mut self, cx: &mut App) {
        if let Some(decorations) = self.decorations.take() {
            decorations.dispose(cx);
        }
        if let Some(editor) = self.editor.take() {
            editor.update(cx, |state, cx| state.close_search(cx));
        }
        self.document = None;
        self.source = None;
        self.selection = None;
        self.in_selection = false;
        self.matches.clear();
        self.match_error = None;
        self.lines.rows.clear();
        self.lines.truncated = false;
        self.current = None;
        self.pending_navigation = None;
        self._edits = None;
        self._observe = None;
    }
}

impl PinaraWorkbench {
    pub(crate) fn handle_editor_bar_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = &event.keystroke;
        let modifiers = key.modifiers;
        if key.key == "escape"
            && !modifiers.control
            && !modifiers.alt
            && !modifiers.platform
            && !modifiers.shift
        {
            self.close_editor_bars(window, cx);
            cx.stop_propagation();
            return;
        }
        if !self.editor_bars.find_open || !modifiers.alt || modifiers.shift || modifiers.platform {
            return;
        }
        match (modifiers.control, key.key.as_str()) {
            (false, "c" | "w" | "r" | "enter") | (true, "enter") => {}
            _ => return,
        }
        cx.stop_propagation();
        if self.editor_bars_are_composing(cx) {
            return;
        }
        match (modifiers.control, key.key.as_str()) {
            (false, "c") => self.editor_find_toggle_case(cx),
            (false, "w") => self.editor_find_toggle_word(cx),
            (false, "r") => self.editor_find_toggle_regex(cx),
            (false, "enter") => self.editor_find_select_all(window, cx),
            (true, "enter") => self.editor_replace_all(window, cx),
            _ => {}
        }
    }

    pub(crate) fn editor_find_toggle_case(&mut self, cx: &mut Context<Self>) {
        if !self.editor_bars_are_composing(cx) {
            self.editor_bars.case_insensitive = !self.editor_bars.case_insensitive;
            self.sync_editor_find_query(cx);
        }
    }

    pub(crate) fn editor_find_toggle_word(&mut self, cx: &mut Context<Self>) {
        if !self.editor_bars_are_composing(cx) {
            self.editor_bars.search.whole_word = !self.editor_bars.search.whole_word;
            self.sync_editor_find_query(cx);
        }
    }

    pub(crate) fn editor_find_toggle_regex(&mut self, cx: &mut Context<Self>) {
        if !self.editor_bars_are_composing(cx) {
            self.editor_bars.search.regular_expression =
                !self.editor_bars.search.regular_expression;
            self.sync_editor_find_query(cx);
        }
    }

    pub(crate) fn open_editor_find_bar(
        &mut self,
        replace_mode: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editor_bars_are_composing(cx) {
            return;
        }
        let Some(tab) = self.active_tab() else {
            return;
        };
        let state = tab.editor.entity().read(cx);
        let selected = state.selected_value().to_string();
        let selection_is_match = self.editor_bars.find_open
            && self.editor_bars.search.document == Some(tab.meta.id)
            && self
                .editor_bars
                .search
                .matches
                .contains(&state.selected_range());
        let selected = if self.editor_bars.search.regular_expression {
            regex::escape(&selected)
        } else {
            selected
        };
        self.editor_bars.find_open = true;
        self.editor_bars.replace_open = replace_mode;
        self.editor_bars.goto_open = false;
        let find_input = self.editor_bars.find_input.clone();
        find_input.update(cx, |input, cx| {
            if !selection_is_match && !selected.is_empty() && !selected.contains(['\r', '\n']) {
                input.set_value(selected, window, cx);
            }
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        self.sync_editor_find_query(cx);
        cx.notify();
    }

    pub(crate) fn close_editor_find_bar(&mut self, cx: &mut Context<Self>) {
        self.editor_bars.find_open = false;
        self.editor_bars.replace_open = false;
        self.editor_bars.search.lines.open = false;
        self.editor_bars.search.release(cx);
        self.sync_keyword_highlight(cx);
        cx.notify();
    }

    /// Also used by the workbench Escape handler so it retains native IME ownership.
    pub(crate) fn close_editor_bars(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.editor_bars_are_composing(cx) {
            return false;
        }
        self.close_editor_find_bar(cx);
        self.editor_bars.goto_open = false;
        if let Some(tab) = self.active_tab() {
            tab.editor
                .entity()
                .update(cx, |state, cx| state.focus(window, cx));
        }
        cx.notify();
        true
    }

    pub(crate) fn editor_bars_are_composing(&self, cx: &App) -> bool {
        (self.editor_bars.find_open
            && (self.editor_bars.find_input.read(cx).is_composing()
                || self.editor_bars.replace_input.read(cx).is_composing()))
            || (self.editor_bars.goto_open && self.editor_bars.goto_input.read(cx).is_composing())
            || self
                .active_tab()
                .is_some_and(|tab| tab.editor.is_composing(cx))
    }

    /// The bars observe workbench notifications, including open, close and tab activation.
    pub(crate) fn sync_editor_find_on_active_tab_changed(&mut self, cx: &mut Context<Self>) {
        self.sync_keyword_highlight(cx);
        if self.editor_bars.find_open
            && self.editor_bars.search.document != self.tab_strip.active_id()
        {
            self.sync_editor_find_query(cx);
        }
        if self.active_tab().is_none() && self.editor_bars.goto_open {
            self.editor_bars.goto_open = false;
            cx.notify();
        }
    }

    pub(crate) fn sync_editor_find_query(&mut self, cx: &mut Context<Self>) {
        self.sync_editor_find_query_inner(true, cx);
    }

    fn sync_editor_find_query_inner(&mut self, select_match: bool, cx: &mut Context<Self>) {
        self.sync_keyword_highlight(cx);
        if !self.editor_bars.find_open || self.editor_bars_are_composing(cx) {
            return;
        }
        let Some(tab) = self.active_tab() else {
            self.close_editor_find_bar(cx);
            return;
        };
        let document = tab.meta.id;
        let editor = tab.editor.entity().clone();
        if self.editor_bars.search.document != Some(document) {
            self.editor_bars.search.release(cx);
            let selection = editor.read(cx).selected_range();
            let search = &mut self.editor_bars.search;
            search.document = Some(document);
            search.editor = Some(editor.clone());
            search.selection = (!selection.is_empty()).then_some(selection);
            search.decorations = Some(editor.update(cx, |state, cx| {
                state.close_search(cx);
                state.create_range_decorations_collection(Vec::new(), cx)
            }));
            search._edits = Some(cx.subscribe(
                &editor,
                move |wb, _, event: &InputEditsEvent, cx| {
                    if wb.editor_bars.search.document != Some(document) {
                        return;
                    }
                    if let Some(selection) = &mut wb.editor_bars.search.selection {
                        for (edit, _) in event.edits() {
                            track_selection(
                                selection,
                                edit.start_byte,
                                edit.old_end_byte,
                                edit.new_end_byte,
                            );
                        }
                    }
                    wb.editor_bars.search.source = None;
                    wb.sync_editor_find_query(cx);
                },
            ));
            search._observe = Some(cx.observe(&editor, move |wb, editor, cx| {
                if wb.editor_bars.search.document != Some(document)
                    || wb.editor_bars_are_composing(cx)
                {
                    return;
                }
                if wb.editor_bars.search.source.as_ref() != Some(editor.read(cx).text()) {
                    wb.sync_editor_find_query(cx);
                    return;
                }
                let selected = editor.read(cx).selected_range();
                let current = wb
                    .editor_bars
                    .search
                    .matches
                    .iter()
                    .position(|range| *range == selected);
                if current.is_some() && current != wb.editor_bars.search.current {
                    wb.editor_bars.search.current = current;
                    wb.refresh_editor_find_highlights(cx);
                    cx.notify();
                }
            }));
        }

        let query = self.editor_bars.find_input.read(cx).value().to_string();
        let options = FindOptions {
            case_sensitive: !self.editor_bars.case_insensitive,
            whole_word: self.editor_bars.search.whole_word,
            regex: self.editor_bars.search.regular_expression,
        };
        let state = editor.read(cx);
        let source = state.text().clone();
        let anchor = state.selected_range().start;
        let search = &mut self.editor_bars.search;
        let query_changed = search.query.configure(query, options);
        if !query_changed && search.source.as_ref() == Some(&source) {
            return;
        }
        let previous = search
            .current
            .and_then(|index| search.matches.get(index))
            .cloned();
        search.match_error = None;
        search.matches = match search.query.matches(
            &source.to_string(),
            search
                .in_selection
                .then_some(search.selection.as_ref())
                .flatten(),
        ) {
            Ok(matches) => matches,
            Err(query::TooManyMatches) => {
                search.match_error = Some(pinara_core::tr!(
                    "panels.editor_bars.too_many_matches",
                    limit = query::MAX_MATCHES
                ));
                Vec::new()
            }
        };
        if let Some(error) = search.error() {
            self.notices.error(error.to_owned());
        }
        search.source = Some(source);
        search
            .lines
            .refresh(search.source.as_ref().unwrap(), &search.matches);
        let pending_navigation = search.pending_navigation.take();
        search.current = if let Some((offset, strict)) = pending_navigation {
            match_at_or_after(&search.matches, offset, strict)
        } else if !query_changed {
            previous
                .as_ref()
                .and_then(|previous| search.matches.iter().position(|range| range == previous))
                .or_else(|| match_at_or_after(&search.matches, anchor, false))
        } else {
            match_at_or_after(&search.matches, anchor, false)
        };
        if select_match && (query_changed || pending_navigation.is_some()) {
            self.select_current_editor_find_match(cx);
        }
        self.refresh_editor_find_highlights(cx);
        cx.notify();
    }

    pub(crate) fn editor_find_toggle_selection(&mut self, cx: &mut Context<Self>) {
        if self.editor_bars_are_composing(cx) {
            return;
        }
        let live_selection = self
            .active_tab()
            .map(|tab| tab.editor.selected_byte_range(cx));
        let search = &mut self.editor_bars.search;
        if !search.in_selection
            && let Some(selection) = live_selection.filter(|range| !range.is_empty())
            && (search.selection.is_none() || !search.matches.contains(&selection))
        {
            search.selection = Some(selection);
        }
        if !search.in_selection && search.selection.is_none() {
            return;
        }
        search.in_selection = !search.in_selection;
        search.source = None;
        self.sync_editor_find_query(cx);
        self.select_current_editor_find_match(cx);
    }

    fn refresh_editor_find_highlights(&self, cx: &mut App) {
        let search = &self.editor_bars.search;
        let Some(decorations) = &search.decorations else {
            return;
        };
        let mut ranges: Vec<_> = search
            .matches
            .iter()
            .cloned()
            .map(|range| RangeDecoration::new(range).with_style(RangeDecorationStyle::Fill))
            .collect();
        if let Some(range) = search.current.and_then(|index| search.matches.get(index)) {
            ranges.push(RangeDecoration::new(range.clone()));
        }
        decorations.set(ranges, cx);
    }

    fn select_current_editor_find_match(&self, cx: &mut App) {
        let search = &self.editor_bars.search;
        if let Some(editor) = &search.editor
            && let Some(range) = search.current.and_then(|index| search.matches.get(index))
        {
            editor.update(cx, |state, cx| state.set_selected_range(range.clone(), cx));
        }
    }

    pub(crate) fn editor_find_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate_editor_find(false, window, cx);
    }

    pub(crate) fn editor_find_previous(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate_editor_find(true, window, cx);
    }

    fn navigate_editor_find(
        &mut self,
        backwards: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editor_bars_are_composing(cx) {
            return;
        }
        if !self.editor_bars.find_open {
            if self.editor_bars.find_input.read(cx).value().is_empty() {
                self.open_editor_find_bar(false, window, cx);
                return;
            }
            self.editor_bars.find_open = true;
            self.editor_bars.goto_open = false;
        }
        self.sync_editor_find_query(cx);
        let Some(editor) = &self.editor_bars.search.editor else {
            return;
        };
        let selected = editor.read(cx).selected_range();
        let search = &mut self.editor_bars.search;
        search.current = navigation_index(&search.matches, search.current, &selected, backwards);
        self.select_current_editor_find_match(cx);
        self.refresh_editor_find_highlights(cx);
        cx.notify();
    }

    pub(crate) fn editor_find_select_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor_bars_are_composing(cx) {
            return;
        }
        self.sync_editor_find_query_inner(false, cx);
        let search = &self.editor_bars.search;
        if search.matches.len() > MAX_SELECTIONS {
            self.report_warning(pinara_core::tr!(
                "panels.editor_bars.too_many_selections",
                limit = MAX_SELECTIONS
            ));
            cx.notify();
            return;
        }
        if search.matches.is_empty() {
            return;
        }
        if let Some(editor) = &search.editor {
            let selections = search
                .matches
                .iter()
                .cloned()
                .map(|range| (range, false))
                .collect();
            editor.update(cx, |state, cx| {
                state.set_selections(selections, cx);
                state.focus(window, cx);
            });
        }
        cx.notify();
    }

    pub(crate) fn editor_find_can_replace(&self, cx: &App) -> bool {
        !self.editor_bars_are_composing(cx)
            && self
                .active_tab()
                .is_some_and(|tab| !tab.is_readonly() && tab.editor.entity().read(cx).is_editable())
    }

    pub(crate) fn editor_replace_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.replace_editor_find_matches(false, window, cx);
    }

    pub(crate) fn editor_replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.replace_editor_find_matches(true, window, cx);
    }

    fn replace_editor_find_matches(
        &mut self,
        all: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editor_find_can_replace(cx) {
            return;
        }
        self.sync_editor_find_query(cx);
        let search = &self.editor_bars.search;
        let ranges = if all {
            search.matches.as_slice()
        } else if let Some(range) = search.current.and_then(|i| search.matches.get(i)) {
            std::slice::from_ref(range)
        } else {
            return;
        };
        if ranges.is_empty() {
            return;
        }
        let Some(tab) = self.active_tab() else {
            return;
        };
        let source = tab.editor.snapshot_text(cx);
        let replacement = self.editor_bars.replace_input.read(cx).value().to_string();
        let (range, replacement) = match search.query.replacement(
            &source,
            ranges,
            &replacement,
            search
                .in_selection
                .then_some(search.selection.as_ref())
                .flatten(),
        ) {
            Ok(change) => change,
            Err(error) => {
                self.report_error(error);
                cx.notify();
                return;
            }
        };
        let next = range.start + replacement.len();
        let empty_match = range.is_empty();
        self.editor_bars.search.pending_navigation = (!all).then_some((next, empty_match));
        // Programmatic replacement bypasses readonly in GPUI, so the caller guard is required.
        let tab = self
            .active_tab()
            .expect("active document was checked above");
        tab.editor
            .entity()
            .update(cx, |state, cx| state.set_selected_range(range.clone(), cx));
        tab.editor.replace_selected_text(replacement, window, cx);
        if empty_match && source == tab.editor.snapshot_text(cx) {
            self.editor_bars.search.source = None;
            self.sync_editor_find_query(cx);
        }
        cx.notify();
    }

    pub(crate) fn open_goto_line_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_tab().is_none() || self.editor_bars_are_composing(cx) {
            return;
        }
        self.close_editor_find_bar(cx);
        self.editor_bars.goto_open = true;
        self.editor_bars.goto_invalid = false;
        let goto_input = self.editor_bars.goto_input.clone();
        goto_input.update(cx, |input, cx| {
            input.set_value(String::new(), window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    pub(crate) fn submit_goto_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor_bars_are_composing(cx) {
            return;
        }
        let raw = self.editor_bars.goto_input.read(cx).value().to_string();
        if let Some((line, column)) = parse_goto_line_spec(&raw) {
            self.jump_active_editor_to_line(line, column, ColumnUnit::Char, window, cx);
            self.editor_bars.goto_open = false;
            self.editor_bars.goto_invalid = false;
        } else {
            self.editor_bars.goto_invalid = true;
            self.notices
                .error(pinara_core::tr!("panels.editor_bars.invalid_location").into());
        }
        cx.notify();
    }
}

#[cfg(test)]
pub(crate) mod tests;

#[cfg(test)]
mod lines_tests;
