use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use gpui_kit::base::input::{Enter, Rope, RopeExt as _};
use gpui_kit::component::{
    ActiveTheme as _,
    highlighter::LanguageRegistry,
    input::{EditorState, InputEvent},
};
use gpui_kit::{
    AnyElement, App, Bounds, ContentMask, Context, Element, ElementId, Focusable as _, Font,
    GlobalElementId, Hsla, InspectorElementId, IntoElement as _, LayoutId, Pixels, Point, Position,
    ShapedLine, SharedString, Style, Task, TextAlign, TextRun, WeakEntity, Window, fill, point, px,
    size,
};
use lsp_types::{CompletionItem, CompletionItemKind, CompletionTextEdit};

use super::EditorAdapter;
use super::lsp_bridge::EditorLspBridge;

/// Maximum bytes scanned on each side of the cursor when harvesting in-buffer identifier words.
/// Keeps keystroke latency sub-0.1ms even on multi-megabyte firmware source files.
const BUFFER_WORD_SCAN_RADIUS_BYTES: usize = 32 * 1024;
/// Maximum candidates retained for `↑` / `↓` inline prediction cycling.
const MAX_INLINE_CANDIDATES: usize = 64;

#[derive(Debug, Clone)]
pub(crate) struct PredictionCandidate {
    /// Full replacement word/text used for deduplication and test inspection.
    pub full_text: String,
    /// Single-line suffix rendered in muted gray immediately after the caret.
    pub suffix: String,
    /// Normalized LSP completion item passed to `EditorState::insert_completion`.
    pub item: CompletionItem,
}

pub(crate) struct TabPredictionState {
    pub start_offset: usize,
    pub cursor_offset: usize,
    pub prefix: String,
    pub candidates: Vec<PredictionCandidate>,
    pub selected_index: usize,
    pub user_cycled: bool,
    pub dismissed: bool,
    pub request_epoch: u64,
    pub _lsp_task: Task<()>,
}

impl Default for TabPredictionState {
    fn default() -> Self {
        Self {
            start_offset: 0,
            cursor_offset: 0,
            prefix: String::new(),
            candidates: Vec::new(),
            selected_index: 0,
            user_cycled: false,
            dismissed: false,
            request_epoch: 0,
            _lsp_task: Task::ready(()),
        }
    }
}

pub(crate) struct TabPredictionController {
    pub highlighter: &'static str,
    pub lsp_bridge: Option<EditorLspBridge>,
    pub tab_width: u8,
    pub line_numbers: bool,
    pub suppress_prediction: bool,
    pub state: TabPredictionState,
}

impl TabPredictionController {
    pub fn new(highlighter: &'static str) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self {
            highlighter,
            lsp_bridge: None,
            tab_width: 4,
            line_numbers: true,
            suppress_prediction: false,
            state: TabPredictionState::default(),
        }))
    }

    pub fn reset(&mut self) {
        let next_epoch = self.state.request_epoch.wrapping_add(1);
        self.state = TabPredictionState {
            request_epoch: next_epoch,
            ..TabPredictionState::default()
        };
    }

    pub fn handle_input_event(
        controller: &Rc<RefCell<Self>>,
        editor: &mut EditorState,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        match event {
            InputEvent::Change => Self::on_editor_change(controller, editor, window, cx),
            InputEvent::Blur | InputEvent::PressEnter { .. } => {
                let had_candidates = {
                    let mut ctrl = controller.borrow_mut();
                    let had = !ctrl.state.candidates.is_empty();
                    ctrl.reset();
                    had
                };
                if had_candidates {
                    cx.notify();
                }
            }
            InputEvent::Focus => {}
        }
    }

    fn on_editor_change(
        controller: &Rc<RefCell<Self>>,
        editor: &mut EditorState,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let (suppress, highlighter, lsp_bridge, prev_cycled_choice) = {
            let ctrl = controller.borrow();
            let prev = if ctrl.state.user_cycled {
                ctrl.state
                    .candidates
                    .get(ctrl.state.selected_index)
                    .map(|c| c.full_text.clone())
            } else {
                None
            };
            (
                ctrl.suppress_prediction,
                ctrl.highlighter,
                ctrl.lsp_bridge.clone(),
                prev,
            )
        };

        if suppress
            || !editor.focus_handle(cx).is_focused(window)
            || !editor.is_editable()
            || editor.is_composing()
            || !editor.selected_range().is_empty()
            || editor.selections().len() != 1
            || editor.completion_menu_state().open
            || editor.code_action_menu_state().open
        {
            controller.borrow_mut().reset();
            return;
        }

        let Some((start, cursor, prefix)) = word_prefix_at_cursor(editor.text(), editor.cursor())
        else {
            controller.borrow_mut().reset();
            return;
        };

        let candidates =
            collect_local_candidates(highlighter, editor.text(), start, cursor, &prefix);
        let (selected_index, user_cycled) = if let Some(prev_full) = prev_cycled_choice
            && let Some(idx) = candidates.iter().position(|c| c.full_text == prev_full)
        {
            (idx, true)
        } else {
            (0, false)
        };

        let epoch = {
            let mut ctrl = controller.borrow_mut();
            let next_epoch = ctrl.state.request_epoch.wrapping_add(1);
            ctrl.state = TabPredictionState {
                start_offset: start,
                cursor_offset: cursor,
                prefix: prefix.clone(),
                candidates,
                selected_index,
                user_cycled,
                dismissed: false,
                request_epoch: next_epoch,
                _lsp_task: Task::ready(()),
            };
            next_epoch
        };

        if let Some(bridge) = lsp_bridge
            && let Some(fetch_task) = bridge.fetch_inline_candidates(editor.text(), cursor, cx)
        {
            let controller_weak = Rc::downgrade(controller);
            let task = cx.spawn_in(window, async move |weak_editor, cx| {
                let items = fetch_task.await;
                if items.is_empty() {
                    return;
                }
                let _ = weak_editor.update_in(cx, |editor, window, cx| {
                    let Some(controller_rc) = controller_weak.upgrade() else {
                        return;
                    };
                    let mut ctrl = controller_rc.borrow_mut();
                    if ctrl.state.request_epoch != epoch
                        || ctrl.state.dismissed
                        || !is_editor_eligible_for_prediction(editor, window, cx)
                        || !buffer_matches_prediction(
                            editor.text(),
                            editor.cursor(),
                            ctrl.state.start_offset,
                            ctrl.state.cursor_offset,
                            &ctrl.state.prefix,
                        )
                    {
                        return;
                    }

                    let mut seen_suffixes: HashSet<String> = ctrl
                        .state
                        .candidates
                        .iter()
                        .map(|c| c.suffix.clone())
                        .collect();
                    let start_offset = ctrl.state.start_offset;
                    let cursor_offset = ctrl.state.cursor_offset;
                    let prefix_ref = ctrl.state.prefix.clone();
                    let mut added = false;

                    for item in items {
                        if ctrl.state.candidates.len() >= MAX_INLINE_CANDIDATES {
                            break;
                        }
                        if let Some(cand) = candidate_from_lsp_item(
                            editor.text(),
                            item,
                            start_offset,
                            cursor_offset,
                            &prefix_ref,
                        ) && seen_suffixes.insert(cand.suffix.clone())
                        {
                            ctrl.state.candidates.push(cand);
                            added = true;
                        }
                    }

                    if added {
                        cx.notify();
                    }
                });
            });
            controller.borrow_mut().state._lsp_task = task;
        }
    }
}

impl EditorAdapter {
    /// Runs a programmatic edit while suppressing automatic inline ghost-text activation.
    pub(crate) fn with_prediction_suppressed<R>(&self, f: impl FnOnce() -> R) -> R {
        {
            let mut ctrl = self.prediction.borrow_mut();
            ctrl.suppress_prediction = true;
            ctrl.reset();
        }
        let out = f();
        self.prediction.borrow_mut().suppress_prediction = false;
        out
    }

    pub(crate) fn clear_prediction(&self, cx: &mut App) {
        let had = {
            let mut ctrl = self.prediction.borrow_mut();
            let had = !ctrl.state.candidates.is_empty();
            ctrl.reset();
            had
        };
        if had {
            self.state.update(cx, |_, cx| cx.notify());
        }
    }

    /// Accepts the currently displayed inline gray prediction (or active LSP popup row) on `Tab`.
    /// Returns `false` when `Tab` should fall through to normal indentation.
    pub(crate) fn complete_on_tab(&self, window: &mut Window, cx: &mut App) -> bool {
        let prediction = self.prediction.clone();
        self.state.update(cx, |editor, cx| {
            if !editor.focus_handle(cx).is_focused(window)
                || !editor.is_editable()
                || editor.is_composing()
                || !editor.selected_range().is_empty()
                || editor.selections().len() != 1
            {
                return false;
            }
            if editor.completion_menu_state().open {
                prediction.borrow_mut().reset();
                let confirm = Enter {
                    secondary: false,
                    shift: false,
                };
                return editor.route_overlay_action(Box::new(confirm), window, cx);
            }
            if editor.code_action_menu_state().open {
                return false;
            }

            // 1. Accept active inline gray prediction if valid at the current caret.
            let active_choice = {
                let ctrl = prediction.borrow();
                if !ctrl.state.dismissed
                    && !ctrl.state.candidates.is_empty()
                    && buffer_matches_prediction(
                        editor.text(),
                        editor.cursor(),
                        ctrl.state.start_offset,
                        ctrl.state.cursor_offset,
                        &ctrl.state.prefix,
                    )
                {
                    let idx = ctrl
                        .state
                        .selected_index
                        .min(ctrl.state.candidates.len() - 1);
                    Some((
                        ctrl.state.start_offset,
                        ctrl.state.cursor_offset,
                        ctrl.state.candidates[idx].item.clone(),
                    ))
                } else {
                    None
                }
            };

            if let Some((start, cursor, item)) = active_choice {
                {
                    let mut ctrl = prediction.borrow_mut();
                    ctrl.suppress_prediction = true;
                    ctrl.reset();
                }
                editor.insert_completion(&item, start..cursor, window, cx);
                prediction.borrow_mut().suppress_prediction = false;
                cx.notify();
                return true;
            }

            // 2. If the user explicitly dismissed prediction at this exact prefix via `Esc`,
            //    let `Tab` perform normal indentation instead of re-completing.
            let dismissed_here = {
                let ctrl = prediction.borrow();
                ctrl.state.dismissed
                    && buffer_matches_prediction(
                        editor.text(),
                        editor.cursor(),
                        ctrl.state.start_offset,
                        ctrl.state.cursor_offset,
                        &ctrl.state.prefix,
                    )
            };
            if dismissed_here {
                return false;
            }

            // 3. Fallback when caret was placed at the end of a prefix without typing yet:
            //    complete immediately with the top local candidate if one exists.
            let Some((start, cursor, prefix)) =
                word_prefix_at_cursor(editor.text(), editor.cursor())
            else {
                return false;
            };
            let highlighter = prediction.borrow().highlighter;
            let candidates =
                collect_local_candidates(highlighter, editor.text(), start, cursor, &prefix);
            let Some(first) = candidates.first() else {
                return false;
            };
            {
                let mut ctrl = prediction.borrow_mut();
                ctrl.suppress_prediction = true;
                ctrl.reset();
            }
            editor.insert_completion(&first.item, start..cursor, window, cx);
            prediction.borrow_mut().suppress_prediction = false;
            cx.notify();
            true
        })
    }

    /// Cycles inline gray prediction to the previous candidate on `Up` (`MoveUp`).
    /// Returns `true` when consumed (more than one active candidate).
    pub(crate) fn select_prev_prediction(&self, window: &mut Window, cx: &mut App) -> bool {
        self.cycle_prediction(-1, window, cx)
    }

    /// Cycles inline gray prediction to the next candidate on `Down` (`MoveDown`).
    /// Returns `true` when consumed (more than one active candidate).
    pub(crate) fn select_next_prediction(&self, window: &mut Window, cx: &mut App) -> bool {
        self.cycle_prediction(1, window, cx)
    }

    fn cycle_prediction(&self, step: isize, window: &mut Window, cx: &mut App) -> bool {
        let prediction = self.prediction.clone();
        self.state.update(cx, |editor, cx| {
            if !is_editor_eligible_for_prediction(editor, window, cx) {
                return false;
            }
            let mut ctrl = prediction.borrow_mut();
            if ctrl.state.dismissed
                || ctrl.state.candidates.len() <= 1
                || !buffer_matches_prediction(
                    editor.text(),
                    editor.cursor(),
                    ctrl.state.start_offset,
                    ctrl.state.cursor_offset,
                    &ctrl.state.prefix,
                )
            {
                return false;
            }
            let len = ctrl.state.candidates.len();
            let cur = ctrl.state.selected_index.min(len - 1);
            let next = if step >= 0 {
                (cur + (step as usize)) % len
            } else {
                let back = ((-step) as usize) % len;
                (cur + len - back) % len
            };
            ctrl.state.selected_index = next;
            ctrl.state.user_cycled = true;
            cx.notify();
            true
        })
    }

    /// Dismisses an active inline gray prediction on `Escape`.
    /// Returns `true` when an active prediction was visible and dismissed.
    pub(crate) fn dismiss_prediction(&self, window: &mut Window, cx: &mut App) -> bool {
        let prediction = self.prediction.clone();
        self.state.update(cx, |editor, cx| {
            if !is_editor_eligible_for_prediction(editor, window, cx)
                || editor.search_session().open
            {
                return false;
            }
            let mut ctrl = prediction.borrow_mut();
            if ctrl.state.dismissed
                || ctrl.state.candidates.is_empty()
                || !buffer_matches_prediction(
                    editor.text(),
                    editor.cursor(),
                    ctrl.state.start_offset,
                    ctrl.state.cursor_offset,
                    &ctrl.state.prefix,
                )
            {
                return false;
            }
            ctrl.state.dismissed = true;
            ctrl.state.candidates.clear();
            ctrl.state._lsp_task = Task::ready(());
            cx.notify();
            true
        })
    }

    #[inline(never)]
    pub(crate) fn render_prediction_ghost_overlay(&self) -> AnyElement {
        InlinePredictionGhostElement {
            editor: self.state.downgrade(),
            prediction: self.prediction.clone(),
            font: self.typography.font.clone(),
        }
        .into_any_element()
    }

    #[cfg(test)]
    pub(crate) fn inline_prediction_suffix(&self, window: &Window, cx: &App) -> Option<String> {
        let editor = self.state.read(cx);
        active_ghost_suffix(editor, &self.prediction.borrow(), window, cx).map(|(s, _)| s)
    }

    #[cfg(test)]
    pub(crate) fn inline_prediction_candidates(&self, window: &Window, cx: &App) -> Vec<String> {
        let editor = self.state.read(cx);
        let ctrl = self.prediction.borrow();
        if !is_editor_eligible_for_prediction(editor, window, cx)
            || ctrl.state.dismissed
            || !buffer_matches_prediction(
                editor.text(),
                editor.cursor(),
                ctrl.state.start_offset,
                ctrl.state.cursor_offset,
                &ctrl.state.prefix,
            )
        {
            return Vec::new();
        }
        ctrl.state
            .candidates
            .iter()
            .map(|c| c.full_text.clone())
            .collect()
    }
}

fn is_word_char(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

fn is_editor_eligible_for_prediction(editor: &EditorState, window: &Window, cx: &App) -> bool {
    editor.focus_handle(cx).is_focused(window)
        && editor.is_editable()
        && !editor.is_composing()
        && editor.selected_range().is_empty()
        && editor.selections().len() == 1
        && !editor.completion_menu_state().open
        && !editor.code_action_menu_state().open
}

fn buffer_matches_prediction(
    text: &Rope,
    live_cursor: usize,
    start_offset: usize,
    cursor_offset: usize,
    prefix: &str,
) -> bool {
    if live_cursor != cursor_offset
        || start_offset >= cursor_offset
        || cursor_offset > text.len()
        || !text.is_char_boundary(start_offset)
        || !text.is_char_boundary(cursor_offset)
    {
        return false;
    }
    if text
        .chars_at(cursor_offset)
        .next()
        .is_some_and(is_word_char)
    {
        return false;
    }
    text.slice(start_offset..cursor_offset) == prefix
}

/// Extracts `(start_byte, cursor_byte, prefix)` when `cursor` sits immediately at the end of a
/// non-numeric identifier/keyword prefix.
fn word_prefix_at_cursor(text: &Rope, cursor: usize) -> Option<(usize, usize, String)> {
    if cursor == 0 || cursor > text.len() || !text.is_char_boundary(cursor) {
        return None;
    }
    if text.chars_at(cursor).next().is_some_and(is_word_char) {
        return None;
    }
    let len: usize = text
        .chars_at(cursor)
        .reversed()
        .take_while(|ch| is_word_char(*ch))
        .map(char::len_utf8)
        .sum();
    if len == 0 {
        return None;
    }
    let start = cursor - len;
    let prefix = text.slice(start..cursor).to_string();
    if prefix.chars().next().is_some_and(|ch| ch.is_numeric()) {
        return None;
    }
    Some((start, cursor, prefix))
}

/// Returns `(ghost_suffix, trailing_line_text)` when an inline gray prediction should be painted.
fn active_ghost_suffix(
    editor: &EditorState,
    ctrl: &TabPredictionController,
    window: &Window,
    cx: &App,
) -> Option<(String, String)> {
    if !is_editor_eligible_for_prediction(editor, window, cx)
        || ctrl.state.dismissed
        || ctrl.state.candidates.is_empty()
    {
        return None;
    }
    let text = editor.text();
    let cursor = editor.cursor();
    if !buffer_matches_prediction(
        text,
        cursor,
        ctrl.state.start_offset,
        ctrl.state.cursor_offset,
        &ctrl.state.prefix,
    ) {
        return None;
    }
    let idx = ctrl
        .state
        .selected_index
        .min(ctrl.state.candidates.len() - 1);
    let suffix = ctrl.state.candidates[idx].suffix.clone();
    if suffix.is_empty() {
        return None;
    }

    let row = editor.cursor_position().line as usize;
    let trailing = if row < text.lines_len() {
        let line_start = text.line_start_offset(row);
        let line = text.slice_line(row);
        // slice_line removes LF but leaves the CR of a CRLF terminator.
        let ends_cr = line.get_byte(line.len().saturating_sub(1)) == Some(b'\r');
        let end = line.len() - usize::from(ends_cr);
        let local_cursor = cursor.saturating_sub(line_start).min(end);
        if line.is_char_boundary(local_cursor) {
            line.slice(local_cursor..end).to_string()
        } else {
            String::new()
        }
    } else {
        String::new()
    };

    Some((suffix, trailing))
}

fn collect_local_candidates(
    highlighter: &str,
    text: &Rope,
    start_offset: usize,
    cursor_offset: usize,
    prefix: &str,
) -> Vec<PredictionCandidate> {
    let mut out = Vec::new();
    let mut seen_words = HashSet::new();

    for kw in keyword_matches(highlighter, prefix) {
        if let Some(suffix) = kw.label.strip_prefix(prefix)
            && !suffix.is_empty()
            && seen_words.insert(kw.label.clone())
        {
            out.push(PredictionCandidate {
                full_text: kw.label.clone(),
                suffix: suffix.to_owned(),
                item: kw,
            });
        }
    }

    for word in buffer_word_matches(text, start_offset, cursor_offset, prefix) {
        if out.len() >= MAX_INLINE_CANDIDATES {
            break;
        }
        if let Some(suffix) = word.strip_prefix(prefix)
            && !suffix.is_empty()
            && seen_words.insert(word.clone())
        {
            out.push(PredictionCandidate {
                full_text: word.clone(),
                suffix: suffix.to_owned(),
                item: CompletionItem {
                    label: word,
                    kind: Some(CompletionItemKind::TEXT),
                    ..Default::default()
                },
            });
        }
    }

    out
}

fn keyword_matches(language: &str, prefix: &str) -> Vec<CompletionItem> {
    let Some(grammar) = LanguageRegistry::singleton()
        .language(language)
        .and_then(|config| config.language)
    else {
        return Vec::new();
    };
    // Anonymous, visible grammar symbols are literal tokens. Keep word tokens only.
    let literals = (0..grammar.node_kind_count() as u16)
        .filter(|&id| grammar.node_kind_is_visible(id) && !grammar.node_kind_is_named(id))
        .filter_map(|id| grammar.node_kind_for_id(id));
    // These grammars group primitive types and some literals into named tokens.
    let extra = match language {
        "c" => "int char float double void bool _Bool true false",
        "cpp" => {
            "int char float double void bool wchar_t char8_t char16_t char32_t true false this nullptr"
        }
        _ => "",
    };
    let mut words = Vec::new();
    for word in literals.chain(extra.split_ascii_whitespace()) {
        if word == prefix {
            continue;
        }
        if word.starts_with(prefix) && word.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            words.push(word);
        }
    }
    words.sort_unstable();
    words.dedup();
    words
        .into_iter()
        .map(|word| CompletionItem {
            label: word.to_owned(),
            kind: Some(CompletionItemKind::KEYWORD),
            ..Default::default()
        })
        .collect()
}

/// Scans identifiers near `start_offset..cursor_offset`, ranked by proximity to `start_offset`.
fn buffer_word_matches(
    text: &Rope,
    start_offset: usize,
    cursor_offset: usize,
    prefix: &str,
) -> Vec<String> {
    let total_len = text.len();
    if total_len == 0 {
        return Vec::new();
    }

    let mut win_start = start_offset.saturating_sub(BUFFER_WORD_SCAN_RADIUS_BYTES);
    while win_start < start_offset && !text.is_char_boundary(win_start) {
        win_start += 1;
    }
    let mut win_end = (cursor_offset + BUFFER_WORD_SCAN_RADIUS_BYTES).min(total_len);
    while win_end > cursor_offset && !text.is_char_boundary(win_end) {
        win_end -= 1;
    }

    let before = text.slice(win_start..start_offset).to_string();
    let after = text.slice(cursor_offset..win_end).to_string();

    // Both scans are already ordered by byte distance when read away from the cursor.
    let mut left = Vec::new();
    collect_matching_identifiers(&before, prefix, |_, end, word| {
        left.push((before.len() - end, word));
    });
    let mut right = Vec::new();
    collect_matching_identifiers(&after, prefix, |start, _, word| {
        right.push((start, word));
    });

    let mut right = right.into_iter().peekable();
    let mut seen = HashSet::new();
    let mut ordered = Vec::new();
    while ordered.len() < MAX_INLINE_CANDIDATES {
        let next = match (left.last(), right.peek()) {
            (Some(a), Some(b)) if a <= b => left.pop(),
            (_, Some(_)) => right.next(),
            _ => left.pop(),
        };
        let Some((_, word)) = next else { break };
        if seen.insert(word) {
            ordered.push(word.to_owned());
        }
    }
    ordered
}

fn collect_matching_identifiers<'a>(
    haystack: &'a str,
    prefix: &str,
    mut on_match: impl FnMut(usize, usize, &'a str),
) {
    let mut tok_start: Option<usize> = None;
    for (idx, ch) in haystack.char_indices() {
        if is_word_char(ch) {
            if tok_start.is_none() {
                tok_start = Some(idx);
            }
        } else if let Some(start) = tok_start.take() {
            let word = &haystack[start..idx];
            if word != prefix
                && word.starts_with(prefix)
                && !word.chars().next().is_some_and(|c| c.is_numeric())
            {
                on_match(start, idx, word);
            }
        }
    }
    if let Some(start) = tok_start {
        let word = &haystack[start..];
        if word != prefix
            && word.starts_with(prefix)
            && !word.chars().next().is_some_and(|c| c.is_numeric())
        {
            on_match(start, haystack.len(), word);
        }
    }
}

fn candidate_from_lsp_item(
    text: &Rope,
    mut item: CompletionItem,
    start_offset: usize,
    cursor_offset: usize,
    prefix: &str,
) -> Option<PredictionCandidate> {
    let (edit_start, edit_end, new_text) = match item.text_edit.as_ref() {
        Some(CompletionTextEdit::Edit(edit)) => (
            text.position_to_offset(&edit.range.start),
            text.position_to_offset(&edit.range.end),
            edit.new_text.clone(),
        ),
        Some(CompletionTextEdit::InsertAndReplace(edit)) => (
            text.position_to_offset(&edit.replace.start),
            text.position_to_offset(&edit.replace.end),
            edit.new_text.clone(),
        ),
        None => {
            let chosen = item
                .insert_text
                .take()
                .unwrap_or_else(|| item.label.clone());
            item.label.clone_from(&chosen);
            (start_offset, cursor_offset, chosen)
        }
    };

    if edit_start > cursor_offset
        || edit_end != cursor_offset
        || !text.is_char_boundary(edit_start)
        || !text.is_char_boundary(cursor_offset)
    {
        return None;
    }

    let existing = text.slice(edit_start..cursor_offset).to_string();
    let suffix = new_text.strip_prefix(&existing)?.to_owned();
    if suffix.is_empty() || suffix.contains(['\r', '\n']) {
        return None;
    }

    let full_text = if edit_start == start_offset {
        new_text
    } else {
        format!("{prefix}{suffix}")
    };

    Some(PredictionCandidate {
        full_text,
        suffix,
        item,
    })
}

struct GhostPaintData {
    origin: Point<Pixels>,
    line_height: Pixels,
    clip_bounds: Bounds<Pixels>,
    shaped: ShapedLine,
    cover_bg: Option<(Bounds<Pixels>, Hsla)>,
}

/// Zero-layout-cost overlay painted immediately after `Editor`'s own prepaint/paint pass,
/// anchoring terminal-style gray completion prediction directly to the live caret geometry.
struct InlinePredictionGhostElement {
    editor: WeakEntity<EditorState>,
    prediction: Rc<RefCell<TabPredictionController>>,
    font: Font,
}

impl Element for InlinePredictionGhostElement {
    type RequestLayoutState = ();
    type PrepaintState = Option<GhostPaintData>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let style = Style {
            position: Position::Absolute,
            ..Style::default()
        };
        let layout_id = window.request_layout(style, [], cx);
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let editor_entity = self.editor.upgrade()?;
        let editor = editor_entity.read(cx);
        let ctrl = self.prediction.borrow();
        let (suffix, trailing) = active_ghost_suffix(editor, &ctrl, window, cx)?;
        let geometry = editor.prepaint_caret_geometry()?;

        let cursor_bounds = geometry.cursor_bounds();
        let line_height = geometry.line_height();
        let input_bounds = geometry.input_bounds();
        let gutter_width = editor.line_number_width();

        let text_left = (input_bounds.origin.x + gutter_width).max(input_bounds.origin.x);
        let text_right = input_bounds.right();
        if text_right <= text_left {
            return None;
        }
        let editor_text_bounds = Bounds::new(
            point(text_left, input_bounds.origin.y),
            size(text_right - text_left, input_bounds.size.height),
        );
        let clip_bounds = intersect_bounds(editor_text_bounds, window.content_mask().bounds)?;

        let origin_x = cursor_bounds.origin.x + cursor_bounds.size.width;
        let origin_y = cursor_bounds.origin.y - (line_height - cursor_bounds.size.height) * 0.5;
        if origin_x >= clip_bounds.right()
            || origin_y + line_height <= clip_bounds.top()
            || origin_y >= clip_bounds.bottom()
        {
            return None;
        }

        let theme = cx.theme();
        let mono_font = self.font.clone();
        let font_size = theme.mono_font_size;
        let ghost_color = if theme.is_dark() {
            theme.muted_foreground.opacity(0.68)
        } else {
            theme.muted_foreground.opacity(0.62)
        };

        let expanded_trailing = expand_trailing_tabs(&trailing, ctrl.tab_width as usize);
        let has_trailing = !expanded_trailing.is_empty();

        let (shaped, cover_bg) = if has_trailing {
            let combined: SharedString = format!("{suffix}{expanded_trailing}").into();
            let runs = [
                TextRun {
                    len: suffix.len(),
                    font: mono_font.clone(),
                    color: ghost_color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                },
                TextRun {
                    len: expanded_trailing.len(),
                    font: mono_font,
                    color: theme.foreground,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                },
            ];
            let shaped = window
                .text_system()
                .shape_line(combined, font_size, &runs, None);
            let editor_bg = theme
                .highlight_theme
                .style
                .editor_background
                .unwrap_or(theme.background);
            let row_bg = if ctrl.line_numbers {
                theme
                    .highlight_theme
                    .style
                    .editor_active_line
                    .unwrap_or(editor_bg)
            } else {
                editor_bg
            };
            let bg_bounds = Bounds::new(
                point(origin_x, origin_y),
                size(shaped.width + px(2.), line_height),
            );
            (shaped, Some((bg_bounds, row_bg)))
        } else {
            let ghost_str: SharedString = suffix.into();
            let run = TextRun {
                len: ghost_str.len(),
                font: mono_font,
                color: ghost_color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped = window
                .text_system()
                .shape_line(ghost_str, font_size, &[run], None);
            (shaped, None)
        };

        Some(GhostPaintData {
            origin: point(origin_x, origin_y),
            line_height,
            clip_bounds,
            shaped,
            cover_bg,
        })
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(data) = prepaint.as_ref() else {
            return;
        };
        window.with_content_mask(
            Some(ContentMask {
                bounds: data.clip_bounds,
            }),
            |window| {
                if let Some((bg_bounds, bg_color)) = data.cover_bg {
                    window.paint_quad(fill(bg_bounds, bg_color));
                }
                let _ = data.shaped.paint(
                    data.origin,
                    data.line_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            },
        );
    }
}

fn expand_trailing_tabs(trailing: &str, tab_width: usize) -> String {
    if !trailing.contains('\t') {
        return trailing.to_owned();
    }
    let spaces = " ".repeat(tab_width.max(1));
    trailing.replace('\t', &spaces)
}

fn intersect_bounds(a: Bounds<Pixels>, b: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
    let left = a.left().max(b.left());
    let top = a.top().max(b.top());
    let right = a.right().min(b.right());
    let bottom = a.bottom().min(b.bottom());
    if right <= left || bottom <= top {
        return None;
    }
    Some(Bounds::new(
        point(left, top),
        size(right - left, bottom - top),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::{InsertReplaceEdit, Position as LspPos, Range as LspRange, TextEdit};

    #[test]
    fn word_prefix_rejects_mid_word_and_numeric_literals() {
        let rope = Rope::from("int foo_bar = 0x1f;");
        // Mid-word after `foo` (before `_bar`) -> None
        assert_eq!(word_prefix_at_cursor(&rope, 7), None);
        // End of `foo_bar` (byte 11) -> Some((4, 11, "foo_bar"))
        assert_eq!(
            word_prefix_at_cursor(&rope, 11),
            Some((4, 11, "foo_bar".to_string()))
        );
        // End of numeric literal `0x1f` (byte 18) -> None
        assert_eq!(word_prefix_at_cursor(&rope, 18), None);
    }

    #[test]
    fn buffer_words_rank_by_proximity_and_handle_multibyte_utf8() {
        let src = "// 注释🚀\nint sys_far = 0;\n/* pad */\nint sys_near = 1;\nsys";
        let rope = Rope::from(src);
        let cursor = src.len();
        let start = cursor - 3;
        let matches = buffer_word_matches(&rope, start, cursor, "sys");
        assert_eq!(matches, vec!["sys_near", "sys_far"]);
    }

    #[test]
    fn buffer_words_merge_equal_distances_before_deduplication_and_limit() {
        let before = "sys_a sys_z ";
        let after = " sys_a sys_z ".repeat(100)
            + &(0..100).map(|i| format!("sys_{i} ")).collect::<String>();
        let rope = Rope::from(format!("{before}sys{after}").as_str());
        let matches = buffer_word_matches(&rope, before.len(), before.len() + 3, "sys");
        assert_eq!(&matches[..3], ["sys_a", "sys_z", "sys_0"]);
        assert_eq!(matches.len(), MAX_INLINE_CANDIDATES);
        assert_eq!(
            matches.last().unwrap(),
            &format!("sys_{}", MAX_INLINE_CANDIDATES - 3)
        );
    }

    #[test]
    fn lsp_candidate_normalizes_text_edit_and_plain_insert_text() {
        let rope = Rope::from("    HAL_");
        let edit_item = CompletionItem {
            label: "HAL_GPIO_Init(GPIO_TypeDef *GPIOx)".to_string(),
            text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                range: LspRange::new(LspPos::new(0, 4), LspPos::new(0, 8)),
                new_text: "HAL_GPIO_Init".to_string(),
            })),
            ..Default::default()
        };
        let cand = candidate_from_lsp_item(&rope, edit_item, 4, 8, "HAL_").expect("edit cand");
        assert_eq!(cand.full_text, "HAL_GPIO_Init");
        assert_eq!(cand.suffix, "GPIO_Init");

        let replace_item = CompletionItem {
            label: "HAL_Delay".to_string(),
            text_edit: Some(CompletionTextEdit::InsertAndReplace(InsertReplaceEdit {
                new_text: "HAL_Delay".to_string(),
                insert: LspRange::new(LspPos::new(0, 4), LspPos::new(0, 8)),
                replace: LspRange::new(LspPos::new(0, 4), LspPos::new(0, 8)),
            })),
            ..Default::default()
        };
        let cand2 =
            candidate_from_lsp_item(&rope, replace_item, 4, 8, "HAL_").expect("replace cand");
        assert_eq!(cand2.suffix, "Delay");

        // Plain `insert_text` without `text_edit` must normalize `insert_text` into `label`
        // so `EditorState::insert_completion` replaces `4..8` instead of duplicating `HAL_`.
        let plain_item = CompletionItem {
            label: "HAL_GetTick()".to_string(),
            insert_text: Some("HAL_GetTick".to_string()),
            ..Default::default()
        };
        let cand3 = candidate_from_lsp_item(&rope, plain_item, 4, 8, "HAL_").expect("plain cand");
        assert_eq!(cand3.suffix, "GetTick");
        assert!(cand3.item.insert_text.is_none());
        assert_eq!(cand3.item.label, "HAL_GetTick");

        // Multi-line snippet suffix is excluded from single-line inline terminal prediction.
        let multiline_item = CompletionItem {
            label: "HAL_Block".to_string(),
            insert_text: Some("HAL_Block {\n}".to_string()),
            ..Default::default()
        };
        assert!(candidate_from_lsp_item(&rope, multiline_item, 4, 8, "HAL_").is_none());
    }
}
