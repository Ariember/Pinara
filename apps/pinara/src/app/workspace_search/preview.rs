use std::{path::PathBuf, time::Duration};

use gpui_kit::{App, base::input::Rope};
use pinara_core::{DocumentId, PinaraError, WorkspaceEpoch, tr};
use pinara_engine::{
    process::CancelToken,
    workspace::search::{MAX_REPLACEMENT_BYTES, TextSearchOptions, TextSearchPattern},
};

use super::{PinaraWorkbench, same_matching_options};
use crate::panels::workspace_search::{ReplacementDocument, ReplacementPreview};

pub(super) const PREVIEW_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_SNAPSHOT_BYTES: usize = 64 * 1024 * 1024;
const MAX_PREVIEW_INPUT_BYTES: usize = 64 * 1024;

#[derive(Clone)]
struct SourceDocument {
    id: DocumentId,
    path: PathBuf,
    version: u64,
    source: Rope,
    editable: bool,
}

#[derive(Clone)]
pub(super) struct PreviewSnapshot {
    epoch: u64,
    workspace_epoch: WorkspaceEpoch,
    root: Option<PathBuf>,
    query: String,
    replacement: String,
    options: TextSearchOptions,
    documents: Vec<SourceDocument>,
}

impl PreviewSnapshot {
    pub(super) fn capture(wb: &PinaraWorkbench, cx: &App) -> Result<Self, PinaraError> {
        let root = wb.workspace_root_path().map(ToOwned::to_owned);
        let search = &wb.workspace_search;
        let query = search.input.read(cx).value();
        let replacement = search.replacement_input.read(cx).value();
        let input_bytes = [
            query.len(),
            replacement.len(),
            search.include_input.read(cx).value().len(),
            search.exclude_input.read(cx).value().len(),
        ]
        .into_iter()
        .try_fold(0usize, |total, length| total.checked_add(length));
        if input_bytes.is_none_or(|bytes| bytes > MAX_PREVIEW_INPUT_BYTES) {
            return Err(snapshot_size_error(MAX_PREVIEW_INPUT_BYTES));
        }
        let mut total = 0usize;
        let mut documents = Vec::new();
        for tab in wb.tabs.values().filter(|tab| {
            !tab.meta.is_untitled
                && root
                    .as_ref()
                    .is_some_and(|root| tab.meta.path.starts_with(root))
        }) {
            let source = tab.editor.entity().read(cx).text();
            total = total
                .checked_add(source.len())
                .ok_or_else(|| snapshot_size_error(MAX_SNAPSHOT_BYTES))?;
            if total > MAX_SNAPSHOT_BYTES {
                return Err(snapshot_size_error(MAX_SNAPSHOT_BYTES));
            }
            // Rope clones share storage. UTF-8 flattening, path filtering, regex
            // compilation, matching and expansion all happen on the worker.
            documents.push(SourceDocument {
                id: tab.meta.id,
                path: tab.meta.path.clone(),
                version: tab.meta.version,
                source: source.clone(),
                editable: wb.workspace_replacement_document_editable(tab.meta.id, cx),
            });
        }
        Ok(Self {
            epoch: search.epoch,
            workspace_epoch: wb.workspace_epoch,
            root,
            query: query.to_string(),
            replacement: replacement.to_string(),
            options: wb.workspace_search_options(cx),
            documents,
        })
    }

    pub(super) fn matches(&self, wb: &PinaraWorkbench, cx: &App) -> bool {
        self.epoch == wb.workspace_search.epoch
            && self.workspace_epoch == wb.workspace_epoch
            && self.root.as_deref() == wb.workspace_root_path()
            && self.query == wb.workspace_search.input.read(cx).value().as_str()
            && self.replacement == wb.workspace_search.replacement_input.read(cx).value().as_str()
            && same_matching_options(&self.options, &wb.workspace_search_options(cx))
            && self.documents.len() == wb.tabs.values().filter(|tab| {
                !tab.meta.is_untitled && self.root.as_ref().is_some_and(|root| tab.meta.path.starts_with(root))
            }).count()
            // Include documents with no matches and excluded paths. They may have
            // changed or been renamed into the search scope while work was pending.
            && self.documents.iter().all(|document| {
                wb.tabs.get(&document.id).is_some_and(|tab| {
                    tab.meta.path == document.path && tab.meta.version == document.version
                        && !tab.meta.is_untitled
                        && tab.editor.entity().read(cx).text() == &document.source
                })
            })
    }

    fn build(&self, cancel: &CancelToken) -> Result<ReplacementPreview, PinaraError> {
        check_cancelled(cancel)?;
        let pattern = TextSearchPattern::compile(&self.query, &self.options)?;
        check_cancelled(cancel)?;
        let mut documents = Vec::new();
        let mut remaining_matches = self.options.max_matches;
        let mut remaining_bytes = MAX_REPLACEMENT_BYTES;
        for document in &self.documents {
            check_cancelled(cancel)?;
            let Some(relative) = self
                .root
                .as_ref()
                .and_then(|root| document.path.strip_prefix(root).ok())
            else {
                continue;
            };
            if !pattern.accepts_path(relative) {
                continue;
            }
            if document.source.len() as u64 > self.options.max_file_bytes {
                return Err(PinaraError::InvalidState(tr!(
                    "workbench.search_options.file_too_large",
                    path = document.path.display()
                )));
            }
            let source = document.source.to_string();
            let edits = pattern.replacements_bounded(
                &source,
                &self.replacement,
                remaining_matches,
                &mut remaining_bytes,
                cancel,
            )?;
            if edits.is_empty() {
                continue;
            }
            if !document.editable {
                return Err(PinaraError::InvalidState(tr!(
                    "workbench.search_options.blocked_document",
                    path = document.path.display()
                )));
            }
            remaining_matches -= edits.len();
            documents.push(ReplacementDocument {
                id: document.id,
                path: document.path.clone(),
                version: document.version,
                source,
                edits,
            });
        }
        check_cancelled(cancel)?;
        documents.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(ReplacementPreview {
            epoch: self.epoch,
            workspace_epoch: self.workspace_epoch,
            documents,
            query: self.query.clone(),
            replacement: self.replacement.clone(),
            options: self.options.clone(),
        })
    }
}

fn snapshot_size_error(limit: usize) -> PinaraError {
    PinaraError::InvalidState(tr!(
        "workbench.search_options.snapshot_too_large",
        limit = limit
    ))
}

fn check_cancelled(cancel: &CancelToken) -> Result<(), PinaraError> {
    if cancel.is_cancelled() {
        return Err(cancelled_error());
    }
    Ok(())
}

fn cancelled_error() -> PinaraError {
    PinaraError::Cancelled(tr!("engine.io.search_cancelled").into())
}

pub(super) fn worker_error() -> PinaraError {
    PinaraError::InvalidState(tr!("workbench.search_options.preview_failed").into())
}

pub(super) async fn preview_in_background(
    snapshot: PreviewSnapshot,
    cancel: CancelToken,
    timeout: Duration,
) -> Result<ReplacementPreview, PinaraError> {
    check_cancelled(&cancel)?;
    let worker_cancel = cancel.clone();
    let worker = tokio::task::spawn_blocking(move || snapshot.build(&worker_cancel));
    wait_for_preview(worker, cancel, timeout).await
}

struct CancelOnDrop(CancelToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

async fn wait_for_preview(
    mut worker: tokio::task::JoinHandle<Result<ReplacementPreview, PinaraError>>,
    cancel: CancelToken,
    timeout: Duration,
) -> Result<ReplacementPreview, PinaraError> {
    let _cancel_on_drop = CancelOnDrop(cancel.clone());
    tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            worker.abort();
            Err(cancelled_error())
        }
        _ = tokio::time::sleep(timeout) => {
            // Aborting a running blocking worker alone would not stop it.
            cancel.cancel();
            worker.abort();
            Err(PinaraError::InvalidState(tr!("workbench.search_options.preview_timeout").into()))
        }
        result = &mut worker => result.unwrap_or_else(|_| Err(worker_error())),
    }
}

#[cfg(test)]
mod tests;
