//! Bounded snapshot comparison above the tab's existing editable document.

mod model;
#[cfg(test)]
mod tests;
mod view;

use super::*;
use gpui_kit::{EntityId, UniformListScrollHandle};
use model::{Difference, Failure, Row};
use pinara_core::tr;
use std::sync::Arc;

static COMPUTATIONS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

#[derive(Clone, Copy, PartialEq, Eq)]
struct InputKey {
    left: EntityId,
    right: EntityId,
    right_revision: u64,
}

impl InputKey {
    fn current(tab: &OpenTab, _cx: &App) -> Option<Self> {
        let left = tab.disk_snapshot.as_ref()?.entity();
        let right = tab.editor.entity();
        Some(Self {
            left: left.entity_id(),
            right: right.entity_id(),
            right_revision: tab.meta.version,
        })
    }
}

struct Worker {
    cancel: CancelToken,
    _task: Task<()>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(Default)]
pub(crate) struct ComparisonState {
    key: Option<InputKey>,
    worker: Option<Worker>,
    result: Option<Arc<Difference>>,
    failure: Option<Failure>,
    selected: Option<usize>,
    rows: Arc<Vec<Row>>,
    presentation: Option<(bool, bool)>,
    scroll: UniformListScrollHandle,
    restored_after_version: Option<u64>,
}

impl ComparisonState {
    pub(crate) fn blocks_auto_save(&self, meta: &DocumentMeta) -> bool {
        self.restored_after_version
            .is_some_and(|version| meta.saved_version <= version)
    }

    pub(crate) fn reset_diff(&mut self) {
        let restored_after_version = self.restored_after_version;
        *self = Self {
            restored_after_version,
            ..Self::default()
        };
    }
}

impl PinaraWorkbench {
    fn ensure_comparison(&mut self, doc: DocumentId, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(&doc) else {
            return;
        };
        let Some(key) = InputKey::current(tab, cx) else {
            tab.comparison.reset_diff();
            return;
        };
        if tab.comparison.key == Some(key) {
            return;
        }
        tab.comparison.worker = None;
        tab.comparison.key = Some(key);
        tab.comparison.result = None;
        tab.comparison.failure = None;
        tab.comparison.selected = None;
        tab.comparison.rows = Arc::new(Vec::new());
        tab.comparison.presentation = None;
        let left = tab.disk_snapshot.as_ref().unwrap().entity().read(cx).text();
        let right = tab.editor.entity().read(cx).text();
        if left.len() > model::MAX_BYTES || right.len() > model::MAX_BYTES {
            tab.comparison.failure = Some(Failure::TooLarge);
            return;
        }
        let (left, right) = (left.clone(), right.clone());
        let cancel = CancelToken::new();
        let worker_cancel = cancel.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.runtime.handle().spawn(async move {
            let work = async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                let permit = COMPUTATIONS.acquire().await.map_err(|_| Failure::Worker)?;
                let check = worker_cancel.clone();
                tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    if check.is_cancelled() {
                        return Err(Failure::Cancelled);
                    }
                    model::compute(left.to_string(), right.to_string(), &check)
                })
                .await
                .map_err(|_| Failure::Worker)?
            };
            let result = tokio::select! {
                _ = worker_cancel.cancelled() => return,
                result = tokio::time::timeout(Duration::from_secs(2), work) => {
                    result.unwrap_or(Err(Failure::Timeout))
                }
            };
            worker_cancel.cancel();
            let _ = tx.send(result);
        });
        let epoch = self.workspace_epoch;
        let task = cx.spawn(async move |this, cx| {
            let result = rx.await.unwrap_or(Err(Failure::Worker));
            let _ = this.update(cx, |this, cx| {
                if this.workspace_epoch != epoch {
                    return;
                }
                let Some(tab) = this.tabs.get_mut(&doc) else {
                    return;
                };
                if tab.comparison.key != Some(key) || InputKey::current(tab, cx) != Some(key) {
                    return;
                }
                tab.comparison.worker = None;
                match result {
                    Ok(result) if matches_text(tab, &result, cx) => {
                        tab.comparison.result = Some(Arc::new(result));
                        tab.comparison.presentation = None;
                    }
                    Ok(_) => {
                        tab.comparison.key = None;
                    }
                    Err(error) => tab.comparison.failure = Some(error),
                }
                cx.notify();
            });
        });
        self.tabs.get_mut(&doc).unwrap().comparison.worker = Some(Worker {
            cancel,
            _task: task,
        });
    }

    pub(super) fn step_comparison(
        &mut self,
        backwards: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.active_tab_id_live() else {
            return;
        };
        self.ensure_comparison(doc, cx);
        let Some(tab) = self.tabs.get(&doc) else {
            return;
        };
        if tab.editor.is_composing(cx) {
            return;
        }
        let Some(result) = &tab.comparison.result else {
            return;
        };
        if let Some(index) = model::step(tab.comparison.selected, result.hunks.len(), backwards) {
            self.select_comparison_hunk(doc, index, window, cx);
        }
    }

    fn select_comparison_hunk(
        &mut self,
        doc: DocumentId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(&doc) else {
            return;
        };
        if tab.editor.is_composing(cx) || InputKey::current(tab, cx) != tab.comparison.key {
            return;
        }
        let Some(result) = tab.comparison.result.as_ref() else {
            return;
        };
        if !matches_text(tab, result, cx) {
            return;
        }
        let Some(hunk) = result.hunks.get(index).cloned() else {
            return;
        };
        if self.active_tab_id_live() != Some(doc) {
            self.activate_tab(doc, window, cx);
        }
        let tab = self.tabs.get_mut(&doc).unwrap();
        tab.comparison.selected = Some(index);
        if let Some(row) = tab
            .comparison
            .rows
            .iter()
            .position(|row| row.hunk == Some(index))
        {
            tab.comparison
                .scroll
                .scroll_to_item(row, ScrollStrategy::Center);
        }
        tab.editor.entity().update(cx, |state, cx| {
            state.set_selected_range(hunk.new, cx);
            state.focus(window, cx);
        });
        cx.notify();
    }

    pub(super) fn restore_comparison_hunk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.active_tab_id_live() else {
            return;
        };
        let Some(tab) = self.tabs.get_mut(&doc) else {
            return;
        };
        let error = restore(tab, window, cx).err();
        if let Some(error) = error {
            self.status_notice = error.to_string();
        }
        cx.notify();
    }
}

fn restore(tab: &mut OpenTab, window: &mut Window, cx: &mut App) -> Result<(), &'static str> {
    let editor = tab.editor.entity();
    if tab.is_readonly() || !editor.read(cx).is_editable() {
        return Err(tr!("editor.comparison.readonly"));
    }
    if editor.read(cx).is_composing() {
        return Err(tr!("editor.comparison.composing"));
    }
    if InputKey::current(tab, cx) != tab.comparison.key {
        return Err(tr!("editor.comparison.stale"));
    }
    let result = tab
        .comparison
        .result
        .as_ref()
        .ok_or(tr!("editor.comparison.stale"))?;
    let hunk = tab
        .comparison
        .selected
        .and_then(|index| result.hunks.get(index))
        .ok_or(tr!("editor.comparison.select"))?;
    // Revalidate actual text at the mutation boundary, including changes before metadata updates.
    if !matches_text(tab, result, cx) {
        return Err(tr!("editor.comparison.stale"));
    }
    let replacement = result.old[hunk.old.clone()].to_string();
    editor.update(cx, |state, cx| {
        state.set_selected_range(hunk.new.clone(), cx);
        state.replace(replacement, window, cx);
        state.focus(window, cx);
    });
    tab.delayed_save = None;
    tab.comparison.restored_after_version = Some(tab.meta.version);
    Ok(())
}

fn matches_text(tab: &OpenTab, result: &Difference, cx: &App) -> bool {
    tab.editor.entity().read(cx).text().len() == result.new.len()
        && tab.editor.snapshot_text(cx) == result.new
        && tab.disk_snapshot.as_ref().is_some_and(|left| {
            left.entity().read(cx).text().len() == result.old.len()
                && left.snapshot_text(cx) == result.old
        })
}
