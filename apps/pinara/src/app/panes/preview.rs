use super::*;

pub(super) struct PendingPreview {
    key: FilePathKey,
    pane: u64,
    replacing: Option<DocumentId>,
    first_new_id: u64,
}

impl PinaraWorkbench {
    /// Tree single-click entry. Normal open paths keep their existing behavior.
    pub(in crate::app) fn open_pane_preview(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_editor_panes();
        let key = FilePathKey::from_path(&path);
        if self
            .panes
            .pending_preview
            .as_ref()
            .is_some_and(|pending| pending.key == key)
        {
            return;
        }
        self.cancel_pending_pane_preview();
        let resumed = self.panes.stale_previews.remove(&key);
        if self.settings_ui.config.preview_tabs
            && self.tab_strip.find_by_path(&path).is_none()
            && (resumed.is_some() || !self.pending_opens.contains_key(&key))
        {
            let pane = self.panes.model.focused;
            let replacing = self.panes.model.group(pane).and_then(|group| {
                group
                    .tabs
                    .iter()
                    .copied()
                    .find(|id| self.panes.previews.contains(id))
            });
            self.panes.pending_preview = Some(PendingPreview {
                key,
                pane,
                replacing,
                first_new_id: resumed.map_or(self.next_doc_id, |pending| pending.first_new_id),
            });
        }
        self.open_path(path, window, cx);
    }

    /// Call for a tree double-click, including while a single-click load is pending.
    pub(in crate::app) fn open_permanent_pane_path(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = FilePathKey::from_path(&path);
        self.cancel_pending_pane_preview();
        self.panes.stale_previews.remove(&key);
        if let Some(id) = self.tab_strip.find_by_path(&path) {
            self.promote_pane_preview(id);
        }
        self.open_path(path, window, cx);
    }

    fn cancel_pending_pane_preview(&mut self) {
        if let Some(pending) = self.panes.pending_preview.take()
            && self.pending_opens.contains_key(&pending.key)
        {
            self.panes
                .stale_previews
                .insert(pending.key.clone(), pending);
        }
    }

    /// Call before handling a new-file load result, after removing its pending-open key.
    pub(in crate::app) fn discard_stale_pane_preview(&mut self, path: &Path) -> bool {
        self.panes
            .stale_previews
            .remove(&FilePathKey::from_path(path))
            .is_some()
    }

    /// Call after loading with the original requested path, or None on failure.
    pub(in crate::app) fn complete_pane_preview(
        &mut self,
        path: &Path,
        opened: Option<DocumentId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = FilePathKey::from_path(path);
        let Some(pending) = self
            .panes
            .pending_preview
            .take_if(|pending| pending.key == key)
        else {
            return;
        };
        let Some(id) = opened else { return };
        self.sync_editor_panes();
        if !self.settings_ui.config.preview_tabs
            || id.0 < pending.first_new_id
            || !self.pane_preview_replaceable(id, cx)
            || self.panes.model.owner(id) != Some(pending.pane)
        {
            return;
        }
        if let Some(previous) = pending.replacing.filter(|previous| *previous != id) {
            let replace = self.panes.previews.contains(&previous)
                && self.panes.model.owner(previous) == Some(pending.pane)
                && self.pane_preview_replaceable(previous, cx);
            if replace {
                self.force_close_tab(previous, window, cx);
            } else {
                self.promote_pane_preview(previous);
            }
        }
        self.panes.previews.insert(id);
        cx.notify();
    }

    /// Call on an accepted user edit, before dirty state can be cleared by save or undo.
    pub(in crate::app) fn promote_pane_preview(&mut self, doc_id: DocumentId) {
        self.panes.previews.remove(&doc_id);
    }

    #[cfg(test)]
    pub(crate) fn is_pane_preview(&self, doc_id: DocumentId) -> bool {
        self.panes.previews.contains(&doc_id)
    }

    /// Applies single-click preview replacement (or double-click promotion) to a newly opened
    /// or activated Git diff tab, mirroring explorer preview behavior.
    pub(crate) fn apply_git_diff_preview_policy(
        &mut self,
        id: DocumentId,
        preview: bool,
        replacing: Option<DocumentId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_editor_panes();
        if !preview || !self.settings_ui.config.preview_tabs {
            self.promote_pane_preview(id);
            return;
        }
        if !self.pane_preview_replaceable(id, cx) {
            return;
        }
        if let Some(previous) = replacing.filter(|previous| *previous != id) {
            let pane = self.panes.model.owner(id);
            let replace = self.panes.previews.contains(&previous)
                && self.panes.model.owner(previous) == pane
                && self.pane_preview_replaceable(previous, cx);
            if replace {
                self.force_close_tab(previous, window, cx);
            } else {
                self.promote_pane_preview(previous);
            }
        }
        self.panes.previews.insert(id);
    }

    pub(crate) fn current_focused_pane_preview(&mut self) -> Option<DocumentId> {
        self.sync_editor_panes();
        let pane = self.panes.model.focused;
        self.panes.model.group(pane).and_then(|group| {
            group
                .tabs
                .iter()
                .copied()
                .find(|id| self.panes.previews.contains(id))
        })
    }

    fn pane_preview_replaceable(&self, id: DocumentId, cx: &App) -> bool {
        self.pending_close.is_none()
            && !self.save_as_prompt_open
            && self.pending_save_as_queue.is_empty()
            && !self.panes.model.pinned.contains(&id)
            && !self.format_tasks.contains_key(&id)
            && self.tabs.get(&id).is_some_and(|tab| {
                (!tab.meta.is_untitled || tab.git_diff.is_some())
                    && !tab.meta.is_dirty()
                    && !tab.meta.external_change_detected
                    && !tab.is_saving
                    && tab.delayed_save.is_none()
                    && tab.pending_reload.is_none()
                    && tab.pending_comparison.is_none()
                    && !tab.comparison.blocks_auto_save(&tab.meta)
                    && !tab.editor.is_composing(cx)
            })
    }
}
