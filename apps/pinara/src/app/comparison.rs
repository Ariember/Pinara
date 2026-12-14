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
    pub(crate) left_missing: bool,
    pub(crate) right_missing: bool,
    pub(crate) git_worktree_root: Option<PathBuf>,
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
            left_missing: false,
            right_missing: false,
            git_worktree_root: None,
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

    pub(super) fn can_step_git_diff_file(&self, doc: DocumentId) -> bool {
        self.resolve_git_diff_file_step(doc, false).is_some()
    }

    pub(super) fn step_git_diff_file(
        &mut self,
        doc: DocumentId,
        backwards: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.resolve_git_diff_file_step(doc, backwards) else {
            return;
        };
        let preview = self.is_pane_preview(doc);
        match target {
            GitDiffStepTarget::Worktree {
                rel_path,
                staging_group,
            } => {
                self.open_git_file_diff_with_mode(rel_path, staging_group, preview, window, cx);
            }
            GitDiffStepTarget::Commit {
                commit_oid,
                parent_oid,
                rel_path,
                orig_path,
            } => {
                self.open_git_commit_file_diff_with_mode(
                    commit_oid, parent_oid, rel_path, orig_path, preview, window, cx,
                );
            }
        }
    }

    fn resolve_git_diff_file_step(
        &self,
        doc: DocumentId,
        backwards: bool,
    ) -> Option<GitDiffStepTarget> {
        let tab = self.tabs.get(&doc)?;
        let snap = self.git_panel.snapshot.as_ref()?;
        let repo_root = tab
            .git_diff
            .as_ref()
            .map(|gd| &gd.key.repo_root)
            .or(tab.comparison.git_worktree_root.as_ref())?;
        if *repo_root != snap.repo_root {
            return None;
        }
        if let Some(gd) = &tab.git_diff
            && let crate::workbench::GitDiffKind::Commit {
                commit_oid,
                parent_oid,
            } = &gd.key.kind
        {
            let detail = self
                .git_panel
                .log
                .detail
                .as_ref()
                .filter(|d| d.full_hash == *commit_oid)?;
            if detail.files.len() <= 1 {
                return None;
            }
            let pos = detail
                .files
                .iter()
                .position(|f| f.rel_path == gd.key.rel_path)?;
            let next_idx = if backwards {
                (pos + detail.files.len() - 1) % detail.files.len()
            } else {
                (pos + 1) % detail.files.len()
            };
            let next = &detail.files[next_idx];
            return Some(GitDiffStepTarget::Commit {
                commit_oid: commit_oid.clone(),
                parent_oid: parent_oid.clone(),
                rel_path: next.rel_path.clone(),
                orig_path: next.orig_path.clone(),
            });
        }

        let (current_rel, is_staged) = if let Some(gd) = &tab.git_diff {
            (
                gd.key.rel_path.clone(),
                matches!(gd.key.kind, crate::workbench::GitDiffKind::Staged),
            )
        } else {
            let rel = tab
                .meta
                .path
                .strip_prefix(&snap.repo_root)
                .ok()?
                .to_string_lossy()
                .replace('\\', "/");
            (rel, false)
        };

        let staging_area = self.settings_ui.config.git_staging_area;
        let rows = pinara_core::build_commit_rows(
            &snap.entries,
            staging_area,
            self.git_panel.sort,
            &HashSet::new(),
        );
        let items: Vec<(pinara_core::GitCommitGroup, &str)> = rows
            .into_iter()
            .filter_map(|row| match row {
                pinara_core::GitCommitTreeRow::File { group, entry_index }
                    if group != pinara_core::GitCommitGroup::Conflicts =>
                {
                    snap.entries
                        .get(entry_index)
                        .map(|e| (group, e.rel_path.as_str()))
                }
                _ => None,
            })
            .collect();
        if items.len() <= 1 {
            return None;
        }
        let pos = items
            .iter()
            .position(|(grp, p)| {
                *p == current_rel
                    && (!staging_area || (*grp == pinara_core::GitCommitGroup::Staged) == is_staged)
            })
            .or_else(|| items.iter().position(|(_, p)| *p == current_rel))?;
        let next_idx = if backwards {
            (pos + items.len() - 1) % items.len()
        } else {
            (pos + 1) % items.len()
        };
        let (next_grp, next_rel) = items[next_idx];
        Some(GitDiffStepTarget::Worktree {
            rel_path: next_rel.to_string(),
            staging_group: staging_area.then_some(next_grp),
        })
    }
}

enum GitDiffStepTarget {
    Worktree {
        rel_path: String,
        staging_group: Option<pinara_core::GitCommitGroup>,
    },
    Commit {
        commit_oid: String,
        parent_oid: Option<String>,
        rel_path: String,
        orig_path: Option<String>,
    },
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
