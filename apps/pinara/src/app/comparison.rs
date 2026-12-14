//! Bounded snapshot comparison above the tab's existing editable document.

mod model;
#[cfg(test)]
mod tests;
mod view;

use super::*;
use gpui_kit::{EntityId, UniformListScrollHandle};
use model::{Difference, Failure, Row};
use pinara_core::tr;
use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

static COMPUTATIONS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
const MAX_SYNTAX_BYTES: usize = 256 * 1024;

pub(crate) struct DiffSyntax {
    pub old: Vec<Vec<(Range<usize>, pinara_markdown::TokenKind)>>,
    pub new: Vec<Vec<(Range<usize>, pinara_markdown::TokenKind)>>,
}

fn highlight_lines(lang: &str, text: &str) -> Vec<Vec<(Range<usize>, pinara_markdown::TokenKind)>> {
    if text.is_empty() {
        return Vec::new();
    }
    let fence = match lang {
        "plaintext" | "asm" | "ld" => return Vec::new(),
        other => other,
    };
    pinara_markdown::highlight_code(Some(fence), text)
        .into_iter()
        .map(|line| {
            line.spans
                .into_iter()
                .filter(|(r, kind)| !r.is_empty() && *kind != pinara_markdown::TokenKind::Plain)
                .collect()
        })
        .collect()
}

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

pub(crate) struct ComparisonState {
    key: Option<InputKey>,
    worker: Option<Worker>,
    result: Option<Arc<Difference>>,
    syntax: Option<Arc<DiffSyntax>>,
    failure: Option<Failure>,
    selected: Option<usize>,
    rows: Arc<Vec<Row>>,
    presentation: Option<(bool, bool)>,
    expanded_sections: HashSet<usize>,
    show_editor: bool,
    scroll: UniformListScrollHandle,
    restored_after_version: Option<u64>,
}

impl Default for ComparisonState {
    fn default() -> Self {
        Self {
            key: None,
            worker: None,
            result: None,
            syntax: None,
            failure: None,
            selected: None,
            rows: Arc::new(Vec::new()),
            presentation: None,
            expanded_sections: HashSet::new(),
            show_editor: true,
            scroll: UniformListScrollHandle::default(),
            restored_after_version: None,
        }
    }
}

impl ComparisonState {
    pub(crate) fn blocks_auto_save(&self, meta: &DocumentMeta) -> bool {
        self.restored_after_version
            .is_some_and(|version| meta.saved_version <= version)
    }

    pub(crate) fn set_show_editor(&mut self, show: bool) {
        self.show_editor = show;
    }

    pub(crate) fn reset_diff(&mut self) {
        let restored_after_version = self.restored_after_version;
        let show_editor = self.show_editor;
        *self = Self {
            restored_after_version,
            show_editor,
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
        tab.comparison.syntax = None;
        tab.comparison.failure = None;
        tab.comparison.selected = None;
        tab.comparison.rows = Arc::new(Vec::new());
        tab.comparison.presentation = None;
        tab.comparison.expanded_sections.clear();
        let lang = tab.editor.language_id().to_string();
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
                tokio::time::sleep(Duration::from_millis(60)).await;
                let permit = COMPUTATIONS.acquire().await.map_err(|_| Failure::Worker)?;
                let check = worker_cancel.clone();
                tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    if check.is_cancelled() {
                        return Err(Failure::Cancelled);
                    }
                    let diff = model::compute(left.to_string(), right.to_string(), &check)?;
                    let syntax = (!check.is_cancelled()
                        && diff.old.len() + diff.new.len() <= MAX_SYNTAX_BYTES)
                        .then(|| DiffSyntax {
                            old: highlight_lines(&lang, &diff.old),
                            new: highlight_lines(&lang, &diff.new),
                        });
                    Ok((diff, syntax))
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
                    Ok((result, syntax)) if matches_text(tab, &result, cx) => {
                        tab.comparison.result = Some(Arc::new(result));
                        tab.comparison.syntax = syntax.map(Arc::new);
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
        match restore(tab, window, cx) {
            Ok(()) => tab.comparison.show_editor = true,
            Err(error) => self.report_error(error.to_string()),
        }
        cx.notify();
    }

    pub(super) fn expand_comparison_section(
        &mut self,
        doc: DocumentId,
        section_start: usize,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.tabs.get_mut(&doc)
            && tab.comparison.expanded_sections.insert(section_start)
        {
            tab.comparison.presentation = None;
            cx.notify();
        }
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
