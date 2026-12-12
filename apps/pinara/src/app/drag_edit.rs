mod paths;
mod text;

#[cfg(test)]
mod tests;

use std::ops::Range;

use gpui_kit::base::input::{EditorState, InputEditsEvent, InputHitArea, Rope};
use gpui_kit::{
    AnyElement, App, Context, CursorStyle, ExternalPaths, Focusable as _, HitboxBehavior,
    IntoElement as _, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, PlatformInput, Point, ScrollEvent, Styled as _, Subscription, Window, canvas,
};
use pinara_core::{DocumentId, WorkspaceEpoch};

use super::PinaraWorkbench;

#[derive(Default)]
pub(super) struct DragEdit {
    gesture: Option<Gesture>,
    replaying: bool,
    paths: paths::PathDrop,
}

impl DragEdit {
    pub(super) fn cancel(&mut self) {
        self.gesture = None;
        self.paths.cancel();
    }
}

struct Gesture {
    document: DocumentId,
    epoch: WorkspaceEpoch,
    version: u64,
    source: Rope,
    selection: Range<usize>,
    reversed: bool,
    down: MouseDownEvent,
    dragging: bool,
    _subscriptions: Vec<Subscription>,
}

impl PinaraWorkbench {
    /// Frame-local listeners leave native selection and scrolling untouched unless armed.
    pub(super) fn editor_drag_layer(doc_id: DocumentId, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity().downgrade();
        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |_, hitbox, window, cx| {
                let _ = view.update(cx, |wb, cx| {
                    if wb
                        .drag_edit
                        .gesture
                        .as_ref()
                        .is_some_and(|g| g.document == doc_id)
                    {
                        if !wb.text_drag_valid(window, cx) {
                            wb.drag_edit.gesture = None;
                        } else if wb.drag_edit.gesture.as_ref().is_some_and(|g| g.dragging) {
                            let cursor = if window.modifiers().control {
                                CursorStyle::DragCopy
                            } else {
                                CursorStyle::ClosedHand
                            };
                            window.set_cursor_style(cursor, &hitbox);
                        }
                    }
                });
                let down_view = view.clone();
                let down_hitbox = hitbox.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if !phase.capture() {
                        return;
                    }
                    let _ = down_view.update(cx, |wb, cx| {
                        if wb.drag_edit.replaying {
                            return;
                        }
                        if wb
                            .drag_edit
                            .gesture
                            .as_ref()
                            .is_some_and(|g| g.document == doc_id)
                        {
                            wb.drag_edit.gesture = None;
                        }
                        if down_hitbox.is_hovered(window)
                            && wb.begin_text_drag(doc_id, event, window, cx)
                        {
                            cx.stop_propagation();
                        }
                    });
                });
                let move_view = view.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if !phase.capture() {
                        return;
                    }
                    let _ = move_view.update(cx, |wb, cx| {
                        if wb
                            .drag_edit
                            .gesture
                            .as_ref()
                            .is_none_or(|g| g.document != doc_id)
                        {
                            return;
                        }
                        if !event.dragging()
                            || event.modifiers.alt
                            || event.modifiers.shift
                            || event.modifiers.platform
                            || !wb.text_drag_valid(window, cx)
                        {
                            wb.drag_edit.gesture = None;
                            return;
                        }
                        let gesture = wb.drag_edit.gesture.as_mut().unwrap();
                        gesture.dragging |=
                            crossed_threshold(gesture.down.position, event.position);
                        cx.notify();
                        cx.stop_propagation();
                    });
                });
                let up_view = view.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if !phase.capture() || event.button != MouseButton::Left {
                        return;
                    }
                    let replay = up_view
                        .update(cx, |wb, cx| {
                            if wb
                                .drag_edit
                                .gesture
                                .as_ref()
                                .is_none_or(|g| g.document != doc_id)
                            {
                                return None;
                            }
                            let valid = wb.text_drag_valid(window, cx)
                                && hitbox.is_hovered(window)
                                && !event.modifiers.alt
                                && !event.modifiers.shift
                                && !event.modifiers.platform;
                            let gesture = wb.drag_edit.gesture.take().unwrap();
                            cx.notify();
                            if !valid {
                                return None;
                            }
                            cx.stop_propagation();
                            if !gesture.dragging
                                && !crossed_threshold(gesture.down.position, event.position)
                            {
                                return Some(gesture.down);
                            }
                            wb.finish_text_drag(gesture, event, window, cx);
                            None
                        })
                        .ok()
                        .flatten();
                    if let Some(down) = replay {
                        let view = up_view.clone();
                        let up = event.clone();
                        // Defer until GPUI has restored its mouse listener list.
                        window.defer(cx, move |window, cx| {
                            let ready = view
                                .update(cx, |wb, cx| {
                                    if !wb.drag_editor_ready(doc_id, window, cx) {
                                        return false;
                                    }
                                    wb.drag_edit.replaying = true;
                                    true
                                })
                                .unwrap_or(false);
                            if ready {
                                window.dispatch_event(PlatformInput::MouseDown(down), cx);
                                window.dispatch_event(PlatformInput::MouseUp(up), cx);
                                let _ = view.update(cx, |wb, _| wb.drag_edit.replaying = false);
                            }
                        });
                    }
                });
                let scroll_view = view.clone();
                window.on_mouse_event(move |_: &ScrollEvent, phase, _, cx| {
                    if phase.capture() {
                        let _ = scroll_view.update(cx, |wb, _| wb.drag_edit.gesture = None);
                    }
                });
                let key_view = view.clone();
                window.on_key_event(move |_: &KeyDownEvent, phase, _, cx| {
                    if phase.capture() {
                        let _ = key_view.update(cx, |wb, _| wb.drag_edit.gesture = None);
                    }
                });
            },
        )
        .absolute()
        .inset_0()
        .size_full()
        .into_any_element()
    }

    fn drag_editor_ready(&self, doc_id: DocumentId, window: &mut Window, cx: &mut App) -> bool {
        self.settings_ui.config.drag_edit
            && window.is_window_active()
            && !cx.has_active_drag()
            && !self.editor_overlay_open(window, cx)
            && self.active_tab().is_some_and(|tab| {
                let state = tab.editor.entity().read(cx);
                tab.meta.id == doc_id
                    && !tab.is_readonly()
                    && state.is_editable()
                    && !state.is_composing()
                    && state.focus_handle(cx).is_focused(window)
            })
    }

    fn text_drag_valid(&self, window: &mut Window, cx: &mut App) -> bool {
        self.drag_edit.gesture.as_ref().is_some_and(|gesture| {
            self.drag_editor_ready(gesture.document, window, cx)
                && self.workspace_epoch == gesture.epoch
                && self.tabs.get(&gesture.document).is_some_and(|tab| {
                    tab.meta.version == gesture.version
                        && tab.editor.entity().read(cx).selections()
                            == [(gesture.selection.clone(), gesture.reversed)]
                })
        })
    }

    fn begin_text_drag(
        &mut self,
        doc_id: DocumentId,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.button != MouseButton::Left
            || event.click_count != 1
            || event.first_mouse
            || event.modifiers.alt
            || event.modifiers.shift
            || event.modifiers.platform
            || !self.drag_editor_ready(doc_id, window, cx)
        {
            return false;
        }
        let tab = self.tabs.get(&doc_id).unwrap();
        let editor = tab.editor.entity().clone();
        let state = editor.read(cx);
        let selections = state.selections();
        let [(selection, reversed)] = selections.as_slice() else {
            return false;
        };
        let Some(offset) = text_offset(state, event.position) else {
            return false;
        };
        if selection.is_empty() || !selection.contains(&offset) {
            return false;
        }
        let mut gesture = Gesture {
            document: doc_id,
            epoch: self.workspace_epoch,
            version: tab.meta.version,
            source: state.text().clone(),
            selection: selection.clone(),
            reversed: *reversed,
            down: event.clone(),
            dragging: false,
            _subscriptions: Vec::new(),
        };
        let focus = state.focus_handle(cx);
        gesture
            ._subscriptions
            .push(cx.on_blur(&focus, window, |wb, _, _| {
                wb.drag_edit.gesture = None;
            }));
        gesture
            ._subscriptions
            .push(cx.observe_window_activation(window, |wb, window, _| {
                if !window.is_window_active() {
                    wb.drag_edit.gesture = None;
                }
            }));
        gesture
            ._subscriptions
            .push(cx.subscribe(&editor, |wb, _, _: &InputEditsEvent, _| {
                wb.drag_edit.gesture = None;
            }));
        self.drag_edit.gesture = Some(gesture);
        true
    }

    fn finish_text_drag(
        &mut self,
        gesture: Gesture,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(&gesture.document) else {
            return;
        };
        let editor = tab.editor.entity();
        let state = editor.read(cx);
        if state.text() != &gesture.source {
            return;
        }
        let Some(target) = text_offset(state, event.position) else {
            return;
        };
        let Some(edit) = text::replacement(
            &gesture.source.to_string(),
            gesture.selection,
            target,
            event.modifiers.control,
        ) else {
            return;
        };
        tab.editor.with_prediction_suppressed(|| {
            editor.update(cx, |state, cx| {
                state.set_selected_range(edit.range, cx);
                state.replace(edit.text, window, cx);
                state.set_selected_range(edit.selection, cx);
            });
        });
    }

    pub(super) fn on_external_paths(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drag_edit.gesture = None;
        if !self.editor_overlay_open(window, cx) {
            self.open_dropped_paths(paths.paths(), window, cx);
        }
    }
}

fn text_offset(state: &EditorState, position: Point<Pixels>) -> Option<usize> {
    if !state.input_bounds().contains(&position) {
        return None;
    }
    match state.hit_test(position)?.area {
        InputHitArea::Text { .. } => Some(state.index_for_mouse_position(position).0),
        _ => None,
    }
}

fn crossed_threshold(start: Point<Pixels>, end: Point<Pixels>) -> bool {
    f32::from(end.x - start.x)
        .abs()
        .max(f32::from(end.y - start.y).abs())
        >= 4.
}
