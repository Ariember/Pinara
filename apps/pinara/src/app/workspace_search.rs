use gpui_kit::{App, Context, Window};
use pinara_core::{ColumnUnit, DocumentId, PinaraError, tr};
use pinara_engine::process::CancelToken;
use pinara_engine::workspace::search::TextSearchOptions;

use super::PinaraWorkbench;
mod preview;
use preview::{PreviewSnapshot, preview_in_background};

impl PinaraWorkbench {
    pub(crate) fn workspace_search_is_composing(&self, cx: &App) -> bool {
        let search = &self.workspace_search;
        [
            &search.input,
            &search.include_input,
            &search.exclude_input,
            &search.replacement_input,
        ]
        .iter()
        .any(|input| input.read(cx).is_composing())
    }

    pub(crate) fn workspace_search_options(&self, cx: &App) -> TextSearchOptions {
        let mut options = self.workspace_search.options.clone();
        options.filter = self.directory_filter.clone();
        options.include_globs = split_globs(&self.workspace_search.include_input.read(cx).value());
        options.exclude_globs = split_globs(&self.workspace_search.exclude_input.read(cx).value());
        options
    }

    pub(crate) fn move_workspace_search_result(&mut self, backwards: bool, cx: &mut Context<Self>) {
        if self.workspace_search_is_composing(cx) {
            return;
        }
        let search = &mut self.workspace_search;
        let len = search
            .result
            .as_ref()
            .map_or(0, |result| result.matches.len());
        if len == 0 {
            return;
        }
        let index = match search.selected {
            Some(index) if backwards => (index + len - 1) % len,
            Some(index) => (index + 1) % len,
            None if backwards => len - 1,
            None => 0,
        };
        search.selected = Some(index);
        search.list.scroll_to_reveal_item(index);
        cx.notify();
    }

    pub(crate) fn open_selected_workspace_search_result(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_search_is_composing(cx)
            || self
                .active_tab()
                .is_some_and(|tab| tab.editor.is_composing(cx))
        {
            return;
        }
        let Some(hit) = self
            .workspace_search
            .selected
            .and_then(|index| self.workspace_search.result.as_ref()?.matches.get(index))
            .cloned()
        else {
            return;
        };
        self.navigate_to_location(
            hit.path,
            true,
            Some(hit.line),
            Some(hit.column),
            ColumnUnit::Char,
            window,
            cx,
        );
    }

    pub(crate) fn preview_workspace_search_replacements(&mut self, cx: &mut Context<Self>) {
        if self.workspace_search_is_composing(cx) {
            return;
        }
        self.workspace_search.cancel();
        self.workspace_search.error = None;
        let snapshot = match PreviewSnapshot::capture(self, cx) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                self.workspace_search.error = Some(error.to_string());
                if let Some(err) = &self.workspace_search.error {
                    self.notices.error(err.clone());
                }
                cx.notify();
                return;
            }
        };
        let epoch = self.workspace_search.epoch;
        let cancel = CancelToken::new();
        self.workspace_search.cancel = Some(cancel.clone());
        self.workspace_search.running = true;
        // This subscription only lives while a preview is computing. The panel's
        // permanent subscription already dismisses published previews on edits.
        let replacement_input = self.workspace_search.replacement_input.clone();
        let replacement_subscription = cx.subscribe(&replacement_input, move |wb, _, event, cx| {
            if matches!(event, gpui_kit::component::input::InputEvent::Change)
                && wb.workspace_search.epoch == epoch
            {
                wb.workspace_search.cancel();
                cx.notify();
            }
        });
        let (tx, rx) = tokio::sync::oneshot::channel();
        let worker_snapshot = snapshot.clone();
        self.runtime.handle().spawn(async move {
            let result =
                preview_in_background(worker_snapshot, cancel, preview::PREVIEW_TIMEOUT).await;
            let _ = tx.send(result);
        });
        self.workspace_search.task = cx.spawn(async move |this, cx| {
            let _replacement_subscription = replacement_subscription;
            let result = rx.await.unwrap_or_else(|_| Err(preview::worker_error()));
            let _ = this.update(cx, |wb, cx| {
                if wb.workspace_search.epoch != epoch {
                    return;
                }
                wb.workspace_search.running = false;
                wb.workspace_search.cancel = None;
                if !snapshot.matches(wb, cx) || wb.workspace_search_is_composing(cx) {
                    wb.workspace_search.error =
                        Some(tr!("workbench.search_options.stale_preview").into());
                } else {
                    match result {
                        Ok(preview) => {
                            if let Some(blocked) = preview.documents.iter().find(|document| {
                                !wb.workspace_replacement_document_editable(document.id, cx)
                            }) {
                                wb.workspace_search.error = Some(tr!(
                                    "workbench.search_options.blocked_document",
                                    path = blocked.path.display()
                                ));
                            } else if preview.documents.is_empty() {
                                wb.workspace_search.error =
                                    Some(tr!("workbench.search_options.no_open_matches").into());
                            } else {
                                wb.workspace_search.preview = Some(preview);
                            }
                        }
                        Err(PinaraError::Cancelled(_)) => {}
                        Err(error) => wb.workspace_search.error = Some(error.to_string()),
                    }
                }
                if let Some(err) = &wb.workspace_search.error {
                    wb.notices.error(err.clone());
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn workspace_replacement_document_editable(&self, id: DocumentId, cx: &App) -> bool {
        self.tabs.get(&id).is_some_and(|tab| {
            !tab.is_readonly()
                && tab.editor.entity().read(cx).is_editable()
                && !tab.editor.is_composing(cx)
                && !tab.is_saving
                && tab.pending_reload.is_none()
                && !tab.meta.external_change_kind.is_active()
                && !self.format_tasks.contains_key(&id)
                && self.pending_close.is_none()
        })
    }

    /// Auto-save must leave a batch replacement pending until the user explicitly saves it.
    pub(crate) fn workspace_replace_blocks_autosave(&self, id: DocumentId) -> bool {
        self.workspace_search
            .pending_manual_save
            .get(&id)
            .is_some_and(|saved_version| {
                self.tabs
                    .get(&id)
                    .is_some_and(|tab| tab.meta.saved_version == *saved_version)
            })
    }

    pub(crate) fn apply_workspace_search_replacements(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_search_is_composing(cx) {
            return;
        }
        let Some(preview) = self.workspace_search.preview.take() else {
            return;
        };
        let options = self.workspace_search_options(cx);
        let unchanged = preview.epoch == self.workspace_search.epoch
            && preview.workspace_epoch == self.workspace_epoch
            && preview.query == self.workspace_search.input.read(cx).value().as_str()
            && preview.replacement
                == self
                    .workspace_search
                    .replacement_input
                    .read(cx)
                    .value()
                    .as_str()
            && same_matching_options(&preview.options, &options)
            && preview.documents.iter().all(|document| {
                self.tabs.get(&document.id).is_some_and(|tab| {
                    tab.meta.path == document.path
                        && tab.meta.version == document.version
                        && tab.editor.snapshot_text(cx) == document.source
                })
            });
        if !unchanged {
            self.workspace_search.error =
                Some(tr!("workbench.search_options.stale_preview").to_string());
            if let Some(err) = &self.workspace_search.error {
                self.notices.error(err.clone());
            }
            cx.notify();
            return;
        }
        if let Some(blocked) = preview
            .documents
            .iter()
            .find(|document| !self.workspace_replacement_document_editable(document.id, cx))
        {
            self.workspace_search.error = Some(tr!(
                "workbench.search_options.blocked_document",
                path = blocked.path.display()
            ));
            if let Some(err) = &self.workspace_search.error {
                self.notices.error(err.clone());
            }
            cx.notify();
            return;
        }
        let mut count = 0;
        for document in preview.documents {
            let mut changed = String::new();
            let mut cursor = 0;
            for edit in &document.edits {
                changed.push_str(&document.source[cursor..edit.range.start]);
                changed.push_str(&edit.text);
                cursor = edit.range.end;
            }
            changed.push_str(&document.source[cursor..]);
            if changed == document.source {
                continue;
            }
            count += 1;
            let tab = &self.tabs[&document.id];
            self.workspace_search
                .pending_manual_save
                .insert(document.id, tab.meta.saved_version);
            tab.editor.entity().update(cx, |editor, cx| {
                editor.set_selected_range(0..document.source.len(), cx)
            });
            tab.editor.replace_selected_text(changed, window, cx);
        }
        self.workspace_search.error = None;
        self.report_success(tr!("workbench.search_options.applied", files = count));
        cx.notify();
    }
}

fn split_globs(value: &str) -> Vec<String> {
    value
        .split(';')
        .map(str::trim)
        .filter(|pattern| !pattern.is_empty())
        .map(str::to_owned)
        .collect()
}

fn same_matching_options(left: &TextSearchOptions, right: &TextSearchOptions) -> bool {
    left.filter == right.filter
        && left.case_sensitive == right.case_sensitive
        && left.whole_word == right.whole_word
        && left.regular_expression == right.regular_expression
        && left.include_globs == right.include_globs
        && left.exclude_globs == right.exclude_globs
        && left.max_matches == right.max_matches
        && left.max_file_bytes == right.max_file_bytes
}

#[cfg(test)]
mod tests;
