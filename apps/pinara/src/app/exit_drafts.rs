//! Explicitly confirmed exit copies and recovery into independent untitled tabs.

mod recovery;
mod snapshot;
mod view;

#[cfg(test)]
mod tests;

use super::PinaraWorkbench;
use gpui_kit::{Context, Task, Window};
use pinara_core::tr;
use pinara_engine::persistence::exit_drafts::{DraftStore, Presence};
use pinara_engine::process::CancelToken;
use std::path::Path;

struct Worker {
    cancel: CancelToken,
    _task: Task<()>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub(crate) struct ExitDrafts {
    store: DraftStore,
    generation: u64,
    worker: Option<Worker>,
    presence: Option<Presence>,
    visible: bool,
    confirm_clear: bool,
    notice: Option<String>,
}

impl ExitDrafts {
    pub(crate) fn new(config_dir: Option<&Path>) -> Self {
        Self {
            store: DraftStore::for_config_dir(config_dir),
            generation: 0,
            worker: None,
            presence: None,
            visible: false,
            confirm_clear: false,
            notice: None,
        }
    }
    pub(crate) fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.worker = None;
        self.confirm_clear = false;
    }
    fn accepts(&self, generation: u64) -> bool {
        self.generation == generation && self.worker.is_some()
    }
}

impl PinaraWorkbench {
    pub(super) fn keep_drafts_and_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.exit_drafts.worker.is_some() {
            return;
        }
        let snapshot = match self.capture_exit_drafts(cx) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                self.status_notice = error;
                cx.notify();
                return;
            }
        };
        self.exit_drafts.cancel();
        let generation = self.exit_drafts.generation;
        let cancel = CancelToken::new();
        let worker_cancel = cancel.clone();
        let store = self.exit_drafts.store.clone();
        let package = snapshot.package.clone();
        let runtime = self.runtime.handle();
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = runtime
                .spawn(async move { store.write(package, worker_cancel).await })
                .await
                .unwrap_or_else(|_| Err(tr!("workbench.drafts.io_failed").into()));
            let _ = this.update_in(cx, |wb, window, cx| {
                if !wb.exit_drafts.accepts(generation) {
                    return;
                }
                wb.exit_drafts.worker = None;
                match result {
                    Ok(receipt) if wb.exit_drafts_match(&snapshot, cx) => {
                        drop(receipt.retain());
                        wb.confirm_discard_and_close_pending(window, cx);
                    }
                    Ok(_) => {
                        wb.status_notice = tr!("workbench.drafts.changed").into();
                        cx.notify();
                    }
                    Err(error) => {
                        wb.exit_drafts.visible = true;
                        wb.exit_drafts.notice = Some(error.clone());
                        wb.status_notice = error;
                        cx.notify();
                    }
                }
            });
        });
        self.exit_drafts.worker = Some(Worker {
            cancel,
            _task: task,
        });
        self.status_notice = tr!("workbench.drafts.busy").into();
        cx.notify();
    }
}
