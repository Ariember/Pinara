use std::collections::{HashMap, VecDeque};

use gpui_kit::base::input::{EditorState, InputEditsEvent, Rope};
use gpui_kit::{App, Entity, EntityId, Global, Subscription};

use super::selection::Rectangle;
use super::text::Selections;

const HISTORY_LIMIT: usize = 100;

#[derive(Default)]
struct Histories {
    editors: HashMap<EntityId, EditorHistory>,
    _new_editors: Option<Subscription>,
}

impl Global for Histories {}

struct EditorHistory {
    current: Selections,
    undo: VecDeque<Selections>,
    redo: Vec<Selections>,
    expanded: Vec<Selections>,
    rectangle: Option<Rectangle>,
    text: Rope,
    edits: VecDeque<EditSelection>,
    _subscriptions: Vec<Subscription>,
}

struct EditSelection {
    before_text: Rope,
    after_text: Rope,
    before: Selections,
    after: Selections,
}

pub(super) fn init(cx: &mut App) {
    if cx.default_global::<Histories>()._new_editors.is_some() {
        return;
    }
    let subscription = cx.observe_new::<EditorState>(|_, _, cx| {
        let editor = cx.entity().downgrade();
        cx.defer(move |cx| {
            if let Some(editor) = editor.upgrade() {
                track(&editor, cx);
            }
        });
    });
    cx.default_global::<Histories>()._new_editors = Some(subscription);
}

pub(super) fn track(editor: &Entity<EditorState>, cx: &mut App) {
    let id = editor.entity_id();
    if cx.default_global::<Histories>().editors.contains_key(&id) {
        return;
    }
    let current = editor.read(cx).selections();
    let text = editor.read(cx).text().clone();
    let selection_subscription = cx.observe(editor, |editor, cx| {
        if editor.read(cx).is_composing() {
            return;
        }
        let current = editor.read(cx).selections();
        let Some(history) = cx
            .default_global::<Histories>()
            .editors
            .get_mut(&editor.entity_id())
        else {
            return;
        };
        if history.current != current {
            push_undo(history, current);
            history.expanded.clear();
            history.rectangle = None;
        }
    });
    let edit_subscription = cx.subscribe(editor, |editor, event: &InputEditsEvent, cx| {
        let Some((_, incoming)) = event.edits().last() else {
            return;
        };
        let incoming = incoming.clone();
        if editor.read(cx).text() != &incoming {
            return;
        }
        let current = editor.read(cx).selections();
        let restore = {
            let Some(history) = cx
                .default_global::<Histories>()
                .editors
                .get_mut(&editor.entity_id())
            else {
                return;
            };
            if history.text == incoming {
                return;
            }
            let previous = std::mem::replace(&mut history.text, incoming.clone());
            let restore = history.edits.iter().rev().find_map(|edit| {
                if edit.after_text == previous && edit.before_text == incoming {
                    Some(edit.before.clone())
                } else if edit.before_text == previous && edit.after_text == incoming {
                    Some(edit.after.clone())
                } else {
                    None
                }
            });
            history.undo.clear();
            history.redo.clear();
            history.expanded.clear();
            history.rectangle = None;
            history.current = restore.clone().unwrap_or(current);
            restore
        };
        if let Some(selections) = restore
            && editor.read(cx).text() == &incoming
        {
            editor.update(cx, |state, cx| state.set_selections(selections, cx));
        }
    });
    let release_subscription = cx.observe_release(editor, move |_, cx| {
        cx.default_global::<Histories>().editors.remove(&id);
    });
    cx.default_global::<Histories>().editors.insert(
        id,
        EditorHistory {
            current,
            undo: VecDeque::new(),
            redo: Vec::new(),
            expanded: Vec::new(),
            rectangle: None,
            text,
            edits: VecDeque::new(),
            _subscriptions: vec![
                selection_subscription,
                edit_subscription,
                release_subscription,
            ],
        },
    );
}

fn push_undo(history: &mut EditorHistory, current: Selections) {
    if history.current == current {
        return;
    }
    history
        .undo
        .push_back(std::mem::replace(&mut history.current, current));
    if history.undo.len() > HISTORY_LIMIT {
        history.undo.pop_front();
    }
    history.redo.clear();
}

pub(super) fn select(editor: &Entity<EditorState>, selections: Selections, cx: &mut App) {
    if selections.is_empty() {
        return;
    }
    let history = cx
        .default_global::<Histories>()
        .editors
        .get_mut(&editor.entity_id())
        .expect("tracked editor");
    push_undo(history, selections.clone());
    editor.update(cx, |state, cx| state.set_selections(selections, cx));
    let actual = editor.read(cx).selections();
    cx.default_global::<Histories>()
        .editors
        .get_mut(&editor.entity_id())
        .expect("tracked editor")
        .current = actual;
}

pub(super) fn cursor_step(editor: &Entity<EditorState>, undo: bool, cx: &mut App) {
    let selections = {
        let history = cx
            .default_global::<Histories>()
            .editors
            .get_mut(&editor.entity_id())
            .expect("tracked editor");
        let target = if undo {
            let Some(target) = history.undo.pop_back() else {
                return;
            };
            history.redo.push(history.current.clone());
            target
        } else {
            let Some(target) = history.redo.pop() else {
                return;
            };
            history.undo.push_back(history.current.clone());
            target
        };
        history.current = target.clone();
        history.expanded.clear();
        history.rectangle = None;
        target
    };
    editor.update(cx, |state, cx| state.set_selections(selections, cx));
}

pub(super) fn expand(editor: &Entity<EditorState>, selections: Selections, cx: &mut App) {
    let current = editor.read(cx).selections();
    if current == selections {
        return;
    }
    let history = cx
        .default_global::<Histories>()
        .editors
        .get_mut(&editor.entity_id())
        .expect("tracked editor");
    if history.expanded.len() == HISTORY_LIMIT {
        history.expanded.remove(0);
    }
    history.expanded.push(current);
    select(editor, selections, cx);
}

pub(super) fn shrink(editor: &Entity<EditorState>, cx: &mut App) {
    let history = cx
        .default_global::<Histories>()
        .editors
        .get_mut(&editor.entity_id())
        .expect("tracked editor");
    let Some(previous) = history.expanded.pop() else {
        return;
    };
    select(editor, previous, cx);
}

pub(super) fn rectangle(editor: &Entity<EditorState>, cx: &mut App) -> Option<Rectangle> {
    cx.default_global::<Histories>()
        .editors
        .get(&editor.entity_id())
        .and_then(|history| history.rectangle)
}

pub(super) fn set_rectangle(editor: &Entity<EditorState>, rectangle: Rectangle, cx: &mut App) {
    cx.default_global::<Histories>()
        .editors
        .get_mut(&editor.entity_id())
        .expect("tracked editor")
        .rectangle = Some(rectangle);
}

pub(super) fn record_edit(
    editor: &Entity<EditorState>,
    before_text: Rope,
    before: Selections,
    after: Selections,
    cx: &mut App,
) {
    let after_text = editor.read(cx).text().clone();
    let history = cx
        .default_global::<Histories>()
        .editors
        .get_mut(&editor.entity_id())
        .expect("tracked editor");
    // Supplement the public replacement API's selection snapshots without replacing native text undo.
    history.edits.push_back(EditSelection {
        before_text,
        after_text: after_text.clone(),
        before,
        after: after.clone(),
    });
    if history.edits.len() > HISTORY_LIMIT {
        history.edits.pop_front();
    }
    history.text = after_text;
    history.current = after;
    history.undo.clear();
    history.redo.clear();
    history.expanded.clear();
    history.rectangle = None;
}
