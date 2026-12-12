//! Portable appearance and editor preferences are reviewed before applying.

mod preview;

use gpui_kit::{Context, PathPromptOptions, Task, Window};
use pinara_core::{AppSettings, tr};
use pinara_engine::persistence::preference_transfer::{
    PreferenceChange, PreferenceImport, export_file, import_file,
};
use pinara_engine::process::CancelToken;

use super::PinaraWorkbench;
use crate::panels::settings::SettingsPage;

struct Worker {
    cancel: CancelToken,
    _task: Task<()>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

struct Preview {
    import: PreferenceImport,
    changes: Vec<PreferenceChange>,
}

impl Preview {
    fn refresh(&mut self, current: &AppSettings) -> Result<bool, String> {
        let changes = self.import.changes(current)?;
        let changed = changes != self.changes;
        self.changes = changes;
        Ok(changed)
    }
}

#[derive(Default)]
pub(crate) struct PreferenceTransfer {
    generation: u64,
    worker: Option<Worker>,
    preview: Option<Preview>,
    notice: Option<String>,
}

impl PreferenceTransfer {
    pub(crate) fn busy(&self) -> bool {
        self.worker.is_some()
    }

    pub(crate) fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.worker = None;
        self.preview = None;
        self.notice = None;
    }

    fn accepts(&self, generation: u64) -> bool {
        generation == self.generation && self.busy()
    }
}

impl PinaraWorkbench {
    fn preferences_available(&mut self, cx: &mut Context<Self>) -> bool {
        if self.settings_ui.config_loaded && self.settings_ui.config_load_error.is_none() {
            return true;
        }
        let notice = tr!("settings.transfer.unavailable").to_owned();
        self.preference_transfer.notice = Some(notice.clone());
        self.report_warning(notice);
        cx.notify();
        false
    }

    pub(crate) fn import_preferences(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.preference_transfer.cancel();
        self.open_settings_modal(Some(SettingsPage::General), window, cx);
        if !self.preferences_available(cx) {
            return;
        }
        let generation = self.preference_transfer.generation;
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr!("settings.transfer.import").into()),
        });
        let cancel = CancelToken::new();
        let worker_cancel = cancel.clone();
        let runtime = self.runtime.handle().clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let selected = match prompt.await {
                Ok(Ok(paths)) => paths.and_then(|paths| paths.into_iter().next()),
                _ => {
                    let _ = this.update(cx, |wb, cx| {
                        wb.finish_preference_transfer(
                            generation,
                            Err(tr!("settings.transfer.io_failed").into()),
                            cx,
                        )
                    });
                    return;
                }
            };
            let Some(path) = selected else {
                let _ = this.update(cx, |wb, cx| wb.cancel_preference_selection(generation, cx));
                return;
            };
            let result = runtime
                .spawn(async move { import_file(&path, &worker_cancel).await })
                .await
                .unwrap_or_else(|_| Err(tr!("settings.transfer.io_failed").into()));
            let _ = this.update_in(cx, |wb, window, cx| {
                if !wb.preference_transfer.accepts(generation) {
                    return;
                }
                wb.preference_transfer.worker = None;
                match result {
                    Ok(import) => match import.changes(&wb.settings_ui.config) {
                        Ok(changes) => {
                            wb.preference_transfer.preview = Some(Preview { import, changes });
                            wb.open_settings_modal(Some(SettingsPage::General), window, cx);
                        }
                        Err(error) => {
                            wb.notices.error(error.clone());
                            wb.preference_transfer.notice = Some(error);
                        }
                    },
                    Err(error) => {
                        wb.notices.error(error.clone());
                        wb.preference_transfer.notice = Some(error);
                    }
                }
                cx.notify();
            });
        });
        self.preference_transfer.worker = Some(Worker {
            cancel,
            _task: task,
        });
        cx.notify();
    }

    pub(crate) fn export_preferences(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.preference_transfer.cancel();
        if !self.preferences_available(cx) {
            return;
        }
        let generation = self.preference_transfer.generation;
        let prompt = cx.prompt_for_new_path(
            self.settings_ui.store.root_dir(),
            Some("pinara-preferences.toml"),
        );
        let settings = self.settings_ui.config.clone();
        let cancel = CancelToken::new();
        let worker_cancel = cancel.clone();
        let runtime = self.runtime.handle().clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let selected = match prompt.await {
                Ok(Ok(path)) => path,
                _ => {
                    let _ = this.update(cx, |wb, cx| {
                        wb.finish_preference_transfer(
                            generation,
                            Err(tr!("settings.transfer.io_failed").into()),
                            cx,
                        )
                    });
                    return;
                }
            };
            let Some(path) = selected else {
                let _ = this.update(cx, |wb, cx| wb.cancel_preference_selection(generation, cx));
                return;
            };
            let result = runtime
                .spawn(export_file(path, settings, worker_cancel))
                .await
                .unwrap_or_else(|_| Err(tr!("settings.transfer.io_failed").into()));
            let _ = this.update(cx, |wb, cx| {
                wb.finish_preference_transfer(generation, result, cx)
            });
        });
        self.preference_transfer.worker = Some(Worker {
            cancel,
            _task: task,
        });
        cx.notify();
    }

    fn cancel_preference_selection(&mut self, generation: u64, cx: &mut Context<Self>) {
        if self.preference_transfer.accepts(generation) {
            self.preference_transfer.cancel();
            cx.notify();
        }
    }

    fn finish_preference_transfer(
        &mut self,
        generation: u64,
        result: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        if !self.preference_transfer.accepts(generation) {
            return;
        }
        self.preference_transfer.worker = None;
        let notice = match result {
            Ok(()) => {
                let msg = tr!("settings.transfer.exported").to_owned();
                self.report_success(msg.clone());
                msg
            }
            Err(err) => {
                self.report_error(err.clone());
                err
            }
        };
        self.preference_transfer.notice = Some(notice);
        cx.notify();
    }

    fn confirm_preference_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.preferences_available(cx) || self.preference_transfer.busy() {
            return;
        }
        let Some(preview) = &mut self.preference_transfer.preview else {
            return;
        };
        let result: Result<_, String> = (|| {
            if preview.refresh(&self.settings_ui.config)? {
                return Err(tr!("settings.transfer.changed").into());
            }
            let mut next = preview.import.merge(&self.settings_ui.config)?;
            next.validate().map_err(|error| error.to_string())?;
            Ok(next)
        })();
        match result {
            Ok(next) => {
                self.preference_transfer.cancel();
                self.update_app_settings(|settings| *settings = next, window, cx);
                self.preference_transfer.notice = Some(tr!("settings.transfer.applied").into());
                self.notices
                    .success(tr!("settings.transfer.applied").into());
            }
            Err(error) => {
                self.notices.error(error.clone());
                self.preference_transfer.notice = Some(error);
            }
        }
        cx.notify();
    }
}

#[cfg(test)]
#[path = "preference_transfer/tests.rs"]
mod tests;
