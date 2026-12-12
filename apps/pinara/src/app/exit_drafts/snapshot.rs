use super::super::PendingCloseAction;
use super::PinaraWorkbench;
use gpui_kit::App;
use pinara_core::{DocumentId, DocumentMeta, WorkspaceEpoch, tr};
use pinara_engine::persistence::exit_drafts::{
    Draft, DraftPackage, MAX_DOCUMENT_BYTES, MAX_DOCUMENTS, MAX_TEXT_BYTES,
};

pub(super) struct Snapshot {
    pub(super) epoch: WorkspaceEpoch,
    pub(super) meta: Vec<DocumentMeta>,
    pub(super) package: DraftPackage,
}
impl PinaraWorkbench {
    fn exit_draft_ids(&self, cx: &App) -> Option<&[DocumentId]> {
        let Some(PendingCloseAction::Close(pending)) = &self.pending_close else {
            return None;
        };
        if !self.settings_ui.config.offer_exit_drafts
            || !pending.close_window_after
            || pending.tab_ids.is_empty()
            || self.save_as_prompt_open
            || !self.pending_save_as_queue.is_empty()
            || self.pending_window_close_after_saves
            || self.document_banner.is_some()
            || self
                .tabs
                .values()
                .any(|tab| tab.is_saving || tab.editor.is_composing(cx))
            || self.tab_strip.dirty_tab_ids() != pending.tab_ids
        {
            return None;
        }
        for id in &pending.tab_ids {
            let tab = self.tabs.get(id)?;
            if !tab.meta.is_dirty()
                || tab.is_readonly()
                || tab.meta.external_change_detected
                || tab.pending_reload.is_some()
                || self.format_tasks.contains_key(id)
            {
                return None;
            }
        }
        Some(&pending.tab_ids)
    }

    pub(super) fn capture_exit_drafts(&self, cx: &App) -> Result<Snapshot, String> {
        let ids = self
            .exit_draft_ids(cx)
            .ok_or_else(|| tr!("workbench.drafts.unavailable").to_owned())?;
        if ids.len() > MAX_DOCUMENTS {
            return Err(tr!("workbench.drafts.too_large").into());
        }
        let mut meta = Vec::with_capacity(ids.len());
        let mut documents = Vec::with_capacity(ids.len());
        let mut total = 0usize;
        for id in ids {
            let tab = &self.tabs[id];
            let len = tab.editor.entity().read(cx).text().len();
            total = total.saturating_add(len);
            if len > MAX_DOCUMENT_BYTES || total > MAX_TEXT_BYTES {
                return Err(tr!("workbench.drafts.too_large").into());
            }
            let cursor = tab.editor.cursor_position(cx);
            documents.push(Draft {
                name: tab
                    .meta
                    .path
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| tr!("workbench.drafts.unnamed").into()),
                text: tab.editor.snapshot_text(cx),
                encoding: tab.meta.encoding,
                line_ending: tab.meta.line_ending,
                cursor: Some((cursor.line, cursor.character)),
            });
            meta.push(tab.meta.clone());
        }
        let package = DraftPackage {
            version: 1,
            documents,
        };
        package.validate()?;
        Ok(Snapshot {
            epoch: self.workspace_epoch,
            meta,
            package,
        })
    }

    pub(super) fn exit_drafts_match(&self, snapshot: &Snapshot, cx: &App) -> bool {
        let Some(ids) = self.exit_draft_ids(cx) else {
            return false;
        };
        self.workspace_epoch == snapshot.epoch
            && ids
                .iter()
                .copied()
                .eq(snapshot.meta.iter().map(|meta| meta.id))
            && snapshot
                .meta
                .iter()
                .zip(&snapshot.package.documents)
                .all(|(meta, draft)| {
                    let tab = &self.tabs[&meta.id];
                    // Text equality also catches edits whose Change event has not yet reached the workbench.
                    tab.meta == *meta && tab.editor.snapshot_text(cx) == draft.text
                })
    }
}
