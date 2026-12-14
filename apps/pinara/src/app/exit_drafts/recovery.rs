use super::{CancelToken, PinaraWorkbench, Worker};
use crate::workbench::OpenTab;
use gpui_kit::{App, Context, Window};
use pinara_core::{ColumnUnit, DocumentId, DocumentMeta, tr};
use pinara_engine::persistence::exit_drafts::DraftPackage;

impl PinaraWorkbench {
    pub(crate) fn check_exit_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.inspect_exit_drafts(false, window, cx);
    }

    pub(in crate::app) fn open_exit_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.inspect_exit_drafts(true, window, cx);
    }

    fn inspect_exit_drafts(&mut self, explicit: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.exit_drafts.worker.is_some() {
            return;
        }
        self.exit_drafts.cancel();
        let generation = self.exit_drafts.generation;
        let cancel = CancelToken::new();
        let worker_cancel = cancel.clone();
        let store = self.exit_drafts.store.clone();
        let runtime = self.runtime.handle();
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = runtime
                .spawn(async move { store.inspect(worker_cancel).await })
                .await
                .unwrap_or_else(|_| Err(tr!("workbench.drafts.io_failed").into()));
            let _ = this.update(cx, |wb, cx| {
                if !wb.exit_drafts.accepts(generation) {
                    return;
                }
                wb.exit_drafts.worker = None;
                match result {
                    Ok(presence) => {
                        wb.exit_drafts.visible = explicit || presence.exists();
                        wb.exit_drafts.notice =
                            (!presence.exists()).then(|| tr!("workbench.drafts.empty").into());
                        wb.exit_drafts.presence = Some(presence);
                    }
                    Err(error) => {
                        wb.exit_drafts.visible = true;
                        wb.exit_drafts.notice = Some(error);
                    }
                }
                cx.notify();
            });
        });
        self.exit_drafts.worker = Some(Worker {
            cancel,
            _task: task,
        });
    }

    fn can_restore_exit_drafts(&self, cx: &App) -> bool {
        self.pending_close.is_none()
            && !self.pending_window_close_after_saves
            && !self.tabs.values().any(|tab| tab.editor.is_composing(cx))
    }

    pub(super) fn restore_exit_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.exit_drafts.worker.is_some() {
            return;
        }
        if !self.can_restore_exit_drafts(cx) {
            self.exit_drafts.notice = Some(tr!("workbench.drafts.unavailable").into());
            cx.notify();
            return;
        }
        let Some(presence) = self.exit_drafts.presence.clone().filter(|p| p.exists()) else {
            return;
        };
        self.exit_drafts.cancel();
        let generation = self.exit_drafts.generation;
        let epoch = self.workspace_epoch;
        let cancel = CancelToken::new();
        let worker_cancel = cancel.clone();
        let store = self.exit_drafts.store.clone();
        let runtime = self.runtime.handle();
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = runtime
                .spawn(async move { store.load(presence, worker_cancel).await })
                .await
                .unwrap_or_else(|_| Err(tr!("workbench.drafts.io_failed").into()));
            let _ = this.update_in(cx, |wb, window, cx| {
                if !wb.exit_drafts.accepts(generation) {
                    return;
                }
                wb.exit_drafts.worker = None;
                if epoch != wb.workspace_epoch || !wb.can_restore_exit_drafts(cx) {
                    wb.exit_drafts.notice = Some(tr!("workbench.drafts.changed").into());
                } else {
                    match result {
                        Ok(package) => {
                            wb.insert_exit_drafts(package, window, cx);
                            wb.exit_drafts.notice = Some(tr!("workbench.drafts.restored").into());
                        }
                        Err(error) => wb.exit_drafts.notice = Some(error),
                    }
                }
                cx.notify();
            });
        });
        self.exit_drafts.worker = Some(Worker {
            cancel,
            _task: task,
        });
        cx.notify();
    }

    fn insert_exit_drafts(
        &mut self,
        package: DraftPackage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for draft in package.documents {
            let id = DocumentId(self.next_doc_id);
            self.next_doc_id += 1;
            let name = tr!("workbench.drafts.restored_name", name = &draft.name);
            let mut meta = DocumentMeta::new_untitled(id, name.clone(), draft.line_ending);
            meta.encoding = draft.encoding;
            meta.mark_edited();
            let (editor, subscription, edits_subscription) = self.create_document_editor(
                id,
                draft.text,
                Some(std::path::Path::new(&draft.name)),
                window,
                cx,
            );
            if let Some((line, column)) = draft.cursor {
                editor.jump_to_line_column(
                    line.saturating_add(1),
                    Some(column.saturating_add(1)),
                    ColumnUnit::Char,
                    window,
                    cx,
                );
            }
            self.tabs.insert(
                id,
                OpenTab {
                    meta,
                    editor,
                    markdown_preview: None,
                    table: Default::default(),
                    disk_snapshot: None,
                    comparison: Default::default(),
                    comparison_label: None,
                    comparison_right_label: None,
                    git_diff: None,
                    pending_comparison: None,
                    is_saving: false,
                    delayed_save: None,
                    pending_reload: None,
                    gutter_preview_enabled: false,
                    suppress_next_change: false,
                    normalizing_for_save: false,
                    _subscription: subscription,
                    _edits_subscription: edits_subscription,
                },
            );
            // Recovery must not trigger tab-switch autosave on an already open document.
            self.tab_strip.open_untitled(id, name);
            self.tab_strip.set_dirty(id, true);
            self.on_pane_tab_activated(id);
        }
        if let Some(id) = self.tab_strip.active_id() {
            if let Some(ix) = self.tab_strip.index_of(id) {
                self.tab_scroll_handle.scroll_to_item(ix);
            }
            let editor = self.tabs[&id].editor.entity().clone();
            window.defer(cx, move |window, cx| {
                editor.update(cx, |state, cx| state.focus(window, cx))
            });
        }
    }

    pub(super) fn clear_exit_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.exit_drafts.confirm_clear || self.exit_drafts.worker.is_some() {
            return;
        }
        let Some(presence) = self.exit_drafts.presence.clone().filter(|p| p.exists()) else {
            return;
        };
        self.exit_drafts.cancel();
        let generation = self.exit_drafts.generation;
        let cancel = CancelToken::new();
        let worker_cancel = cancel.clone();
        let store = self.exit_drafts.store.clone();
        let runtime = self.runtime.handle();
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = runtime
                .spawn(async move { store.clear(presence, worker_cancel).await })
                .await
                .unwrap_or_else(|_| Err(tr!("workbench.drafts.io_failed").into()));
            let _ = this.update(cx, |wb, cx| {
                if !wb.exit_drafts.accepts(generation) {
                    return;
                }
                wb.exit_drafts.worker = None;
                match result {
                    Ok(()) => {
                        wb.exit_drafts.presence = None;
                        wb.exit_drafts.visible = false;
                        wb.exit_drafts.notice = None;
                    }
                    Err(error) => wb.exit_drafts.notice = Some(error),
                }
                cx.notify();
            });
        });
        self.exit_drafts.worker = Some(Worker {
            cancel,
            _task: task,
        });
        cx.notify();
    }
}
