//! Opt-in restoration of named tabs and independently controlled recent paths.
//! Explicit startup paths and subsequent editing take precedence over restoration.
//! Only metadata is saved locally. Unsaved contents and workspace trust are never restored.

mod failure;
mod recent;
mod restore;
mod save;

#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::{AnyElement, App, Context, FocusHandle, Task, Window};
use pinara_core::{DocumentId, FilePathKey, PinaraError, TextEncoding, WorkspaceEpoch, tr};
use pinara_engine::persistence::PersistenceWriteOutcome;
use pinara_engine::persistence::editor_session::{
    EditorSessionStore, EditorState, EditorTab, MAX_SESSION_TABS,
};

use super::PinaraWorkbench;

const IO_TIMEOUT: Duration = Duration::from_secs(5);
type SaveResult = Result<PersistenceWriteOutcome, PinaraError>;
type PendingSave = Rc<RefCell<Option<tokio::sync::oneshot::Receiver<SaveResult>>>>;

async fn load_state(store: &EditorSessionStore) -> Result<EditorState, PinaraError> {
    tokio::time::timeout(IO_TIMEOUT, store.load())
        .await
        .unwrap_or_else(|_| {
            Err(PinaraError::InvalidState(
                tr!("workbench.editor_session.load_failed").into(),
            ))
        })
}

pub(crate) struct EditorSession {
    store: EditorSessionStore,
    state: EditorState,
    persisted: Option<EditorState>,
    pending_state: Option<EditorState>,
    retry_after: Option<Instant>,
    save_error_reported: bool,
    loaded: bool,
    load_failed: bool,
    preferences: Option<(bool, bool, bool)>,
    clear_on_load: (bool, bool, bool),
    captured_workspace: Option<FilePathKey>,
    document_epochs: HashMap<DocumentId, WorkspaceEpoch>,
    cursors: HashMap<DocumentId, (u64, usize, (u32, u32))>,
    disk_encodings: HashMap<DocumentId, TextEncoding>,
    load: Option<tokio::task::JoinHandle<()>>,
    ticker: Option<Task<()>>,
    pending_save: PendingSave,
    closing_write: bool,
    close_failed: bool,
    skip_close_save: bool,
    startup: Option<restore::Startup>,
    restore: Option<restore::Restore>,
    in_flight: Option<restore::PendingOpen>,
    rejected_open: Option<FilePathKey>,
    recent: Option<recent::Recent>,
    recent_check: Option<tokio::task::JoinHandle<()>>,
    recent_generation: u64,
}

impl EditorSession {
    pub(crate) fn new(config_dir: Option<&Path>) -> Self {
        Self {
            store: EditorSessionStore::for_config_dir(config_dir),
            state: EditorState::default(),
            persisted: None,
            pending_state: None,
            retry_after: None,
            save_error_reported: false,
            loaded: false,
            load_failed: false,
            preferences: None,
            clear_on_load: (false, false, false),
            captured_workspace: None,
            document_epochs: HashMap::new(),
            cursors: HashMap::new(),
            disk_encodings: HashMap::new(),
            load: None,
            ticker: None,
            pending_save: Rc::default(),
            closing_write: false,
            close_failed: false,
            skip_close_save: false,
            startup: None,
            restore: None,
            in_flight: None,
            rejected_open: None,
            recent: None,
            recent_check: None,
            recent_generation: 0,
        }
    }
}

impl Drop for EditorSession {
    fn drop(&mut self) {
        if let Some(task) = self.load.take() {
            task.abort();
        }
        if let Some(task) = self.recent_check.take() {
            task.abort();
        }
    }
}

impl PinaraWorkbench {
    pub(crate) async fn preload_editor_session() -> Result<EditorState, PinaraError> {
        load_state(&EditorSessionStore::for_config_dir(None)).await
    }

    fn capture_window_placement(&mut self, window: &Window, cx: &App) {
        if self.editor_session.loaded
            && !self.editor_session.load_failed
            && self.settings_ui.config_loaded
            && self.settings_ui.config.remember_window_position
            && let Some(placement) = crate::window_placement::capture(window, cx)
        {
            self.editor_session.state.window = Some(placement);
        }
    }

    /// Runs only after the existing dirty-document close confirmation has succeeded.
    pub(crate) fn finish_editor_session_before_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.editor_session.skip_close_save {
            return false;
        }
        if self.editor_session.closing_write {
            return true;
        }
        self.capture_window_placement(window, cx);
        self.persist_editor_session(cx);
        let pending = self.editor_session.pending_save.borrow_mut().take();
        let Some(pending) = pending else {
            return false;
        };
        let snapshot = self.editor_session.pending_state.take();
        self.editor_session.close_failed = false;
        self.editor_session.closing_write = true;
        let id = self.alloc_io_task_id();
        let task = cx.spawn_in(window, async move |this, window| {
            let result = pending.await;
            let _ = this.update_in(window, |this, window, cx| {
                this.io_tasks.remove(&id);
                this.editor_session.closing_write = false;
                let written = matches!(result, Ok(Ok(PersistenceWriteOutcome::Written)));
                this.editor_session.complete_save(snapshot, written);
                if !written {
                    this.editor_session.close_failed = true;
                    this.push_log(tr!("workbench.editor_session.save_failed"));
                    this.report_error(tr!("workbench.editor_session.save_failed").into());
                    cx.notify();
                    return;
                }
                this.finalize_window_close(window, cx);
            });
        });
        self.io_tasks.insert(id, task);
        true
    }

    pub(crate) fn start_editor_session(
        &mut self,
        allow_restore: bool,
        preloaded: Option<Result<EditorState, PinaraError>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editor_session.ticker.is_some() {
            return;
        }
        self.sync_editor_session_preferences();
        if allow_restore {
            self.editor_session.startup = Some(restore::Startup {
                epoch: self.workspace_epoch,
                guard: self.editor_session_guard(cx),
            });
        }
        let store = self.editor_session.store.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.editor_session.load = Some(self.runtime.handle().spawn(async move {
            let result = match preloaded {
                Some(state) => state,
                None => load_state(&store).await,
            };
            let _ = tx.send(result);
        }));
        let task = cx.spawn_in(window, async move |this, window| {
            let Ok(result) = rx.await else {
                return;
            };
            if this
                .update_in(window, |this, window, cx| {
                    this.editor_session.loaded = true;
                    this.editor_session.load = None;
                    match result {
                        Ok(mut state) => {
                            this.editor_session.persisted = Some(state.clone());
                            // Successful opens that preceded the read must survive loading old history.
                            for path in this.editor_session.state.recent_files.iter().rev() {
                                state.remember(path.clone(), false);
                            }
                            for path in this.editor_session.state.recent_folders.iter().rev() {
                                state.remember(path.clone(), true);
                            }
                            let clear = this.editor_session.clear_on_load;
                            state.apply_preferences(!clear.0, !clear.1, !clear.2);
                            this.editor_session.state = state;
                            this.capture_window_placement(window, cx);
                        }
                        Err(_) => {
                            this.editor_session.load_failed = true;
                            this.editor_session.startup = None;
                            this.report_error(tr!("workbench.editor_session.load_failed").into());
                        }
                    }
                    cx.notify();
                })
                .is_err()
            {
                return;
            }
            loop {
                window
                    .background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                if this
                    .update_in(window, |this, window, cx| {
                        this.capture_window_placement(window, cx);
                        this.advance_editor_session(window, cx);
                        this.persist_editor_session_inner(false, cx);
                    })
                    .is_err()
                {
                    return;
                }
            }
        });
        self.editor_session.ticker = Some(task);
        let pending = self.editor_session.pending_save.clone();
        let weak = cx.weak_entity();
        let runtime = self.runtime.clone();
        // Capture the queue independently so the final write also drains after window release.
        let app: &App = cx;
        app.on_app_quit(move |cx| {
            let runtime = runtime.clone();
            let executor = cx.background_executor().clone();
            let _ = weak.update(cx, |this, cx| {
                this.persist_editor_session(cx);
                this.editor_session.ticker = None;
            });
            let pending = pending.borrow_mut().take();
            async move {
                if let Some(pending) = pending
                    && !matches!(pending.await, Ok(Ok(PersistenceWriteOutcome::Written)))
                {
                    tracing::warn!("{}", tr!("workbench.editor_session.save_failed"));
                }
                executor
                    .spawn(async move {
                        drop(runtime);
                    })
                    .await;
            }
        })
        .detach();
    }

    pub(crate) fn record_recent_file(
        &mut self,
        document: DocumentId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish_editor_session_open(document, window, cx);
        self.editor_session
            .document_epochs
            .insert(document, self.workspace_epoch);
        if let Some(tab) = self.tabs.get(&document)
            && !tab.meta.is_dirty()
        {
            self.editor_session
                .disk_encodings
                .insert(document, tab.meta.encoding);
        }
        if self
            .tabs
            .get(&document)
            .is_some_and(|tab| !tab.meta.is_untitled)
            && let Some(root) = self.workspace_root_path()
        {
            self.editor_session.captured_workspace = Some(FilePathKey::from_path(root));
        }
        self.sync_editor_session_preferences();
        if self.settings_ui.config_loaded
            && self.settings_ui.config.remember_recent_files
            && let Some(tab) = self.tabs.get(&document)
            && !tab.meta.is_untitled
        {
            self.editor_session
                .state
                .remember(tab.meta.path.clone(), false);
        }
        self.persist_editor_session(cx);
    }

    pub(crate) fn record_recent_folder(&mut self, path: &Path) {
        self.sync_editor_session_preferences();
        if self.settings_ui.config_loaded && self.settings_ui.config.remember_recent_folders {
            // The session ticker and close handler persist successful opens together with tab state.
            self.editor_session.state.remember(path.to_path_buf(), true);
        }
    }

    pub(crate) fn clear_captured_workspace_on_close(&mut self, cx: &mut Context<Self>) {
        self.editor_session.startup = None;
        self.editor_session.restore = None;
        self.editor_session.captured_workspace = None;
        if self.editor_session.loaded && !self.editor_session.load_failed {
            self.editor_session.state.workspace = None;
            self.editor_session.state.tabs.clear();
            self.editor_session.state.active_path = None;
            self.persist_editor_session(cx);
        }
    }

    pub(crate) fn persist_editor_session(&mut self, cx: &mut Context<Self>) {
        self.persist_editor_session_inner(true, cx);
    }

    fn persist_editor_session_inner(&mut self, explicit: bool, cx: &mut Context<Self>) {
        if self.editor_session.closing_write || self.editor_session.skip_close_save {
            return;
        }
        if self.editor_session.poll_save() {
            self.status_notice = tr!("workbench.editor_session.save_failed").into();
            cx.notify();
        }
        self.sync_editor_session_preferences();
        if !self.editor_session.loaded
            || self.editor_session.load_failed
            || !self.settings_ui.config_loaded
        {
            return;
        }
        let config = &self.settings_ui.config;
        if !config.restore_editor_tabs {
            self.editor_session.startup = None;
            self.editor_session.restore = None;
        }
        if config.restore_editor_tabs
            && self.editor_session.startup.is_none()
            && self.editor_session.restore.is_none()
            && self.editor_session.in_flight.is_none()
        {
            let workspace = self
                .workspace_root_path()
                .filter(|_| self.workspace_root_ready_epoch == Some(self.workspace_epoch))
                .map(Path::to_path_buf);
            let tabs = if workspace.is_some() {
                self.editor_session
                    .document_epochs
                    .retain(|id, _| self.tabs.contains_key(id));
                self.editor_session
                    .cursors
                    .retain(|id, _| self.tabs.contains_key(id));
                self.editor_session
                    .disk_encodings
                    .retain(|id, _| self.tabs.contains_key(id));
                self.tab_strip
                    .tabs()
                    .iter()
                    .filter_map(|record| {
                        let tab = self.tabs.get(&record.doc_id)?;
                        if tab.meta.is_untitled
                            || self.editor_session.document_epochs.get(&record.doc_id)
                                != Some(&self.workspace_epoch)
                        {
                            return None;
                        }
                        let offset = tab.editor.cursor_byte_offset(cx);
                        let cached = self.editor_session.cursors.get(&record.doc_id);
                        let (line, column) = if let Some((version, cached_offset, position)) =
                            cached
                            && *version == tab.meta.version
                            && *cached_offset == offset
                        {
                            *position
                        } else {
                            let cursor = tab.editor.cursor_position(cx);
                            let position = (cursor.line, cursor.character);
                            self.editor_session
                                .cursors
                                .insert(record.doc_id, (tab.meta.version, offset, position));
                            position
                        };
                        if !tab.meta.is_dirty() {
                            self.editor_session
                                .disk_encodings
                                .insert(record.doc_id, tab.meta.encoding);
                        }
                        Some(EditorTab {
                            path: tab.meta.path.clone(),
                            // An unsaved encoding conversion does not describe the disk bytes.
                            encoding: self
                                .editor_session
                                .disk_encodings
                                .get(&record.doc_id)
                                .copied(),
                            readonly: tab.editor.is_manual_readonly(),
                            line,
                            column,
                        })
                    })
                    .take(MAX_SESSION_TABS)
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            let active_path = self
                .active_tab_path()
                .filter(|active| {
                    tabs.iter().any(|tab| {
                        FilePathKey::from_path(&tab.path) == FilePathKey::from_path(active)
                    })
                })
                .map(Path::to_path_buf);
            let workspace_key = workspace.as_deref().map(FilePathKey::from_path);
            if workspace.is_some()
                && (!tabs.is_empty()
                    || (self.editor_session.captured_workspace.is_some()
                        && self.editor_session.captured_workspace == workspace_key))
            {
                self.editor_session.captured_workspace = workspace_key;
                self.editor_session.state.workspace = workspace;
                self.editor_session.state.tabs = tabs;
                self.editor_session.state.active_path = active_path;
            }
        }
        let handle = self.runtime.handle();
        self.editor_session.save(&handle, explicit);
    }

    fn sync_editor_session_preferences(&mut self) {
        if !self.settings_ui.config_loaded {
            return;
        }
        let config = &self.settings_ui.config;
        let current = (
            config.restore_editor_tabs,
            config.remember_recent_files,
            config.remember_recent_folders,
        );
        if !config.remember_window_position {
            self.editor_session.state.window = None;
        }
        if let Some(previous) = self.editor_session.preferences.replace(current) {
            let clear = (
                previous.0 && !current.0,
                previous.1 && !current.1,
                previous.2 && !current.2,
            );
            self.editor_session
                .state
                .apply_preferences(!clear.0, !clear.1, !clear.2);
            if !self.editor_session.loaded {
                self.editor_session.clear_on_load.0 |= clear.0;
                self.editor_session.clear_on_load.1 |= clear.1;
                self.editor_session.clear_on_load.2 |= clear.2;
            }
        } else {
            if current.1 {
                for record in self.tab_strip.tabs() {
                    if !record.is_untitled {
                        self.editor_session
                            .state
                            .remember(record.path.clone(), false);
                    }
                }
            }
            if current.2
                && self.workspace_root_ready_epoch == Some(self.workspace_epoch)
                && let Some(path) = self.workspace_root_path().map(Path::to_path_buf)
            {
                self.editor_session.state.remember(path, true);
            }
        }
    }
}
