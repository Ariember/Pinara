use std::time::Instant;

use pinara_core::ColumnUnit;

use super::*;

#[cfg(test)]
mod tests;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Guard {
    active: Option<DocumentId>,
    documents: Vec<(DocumentId, u64, std::ops::Range<usize>, usize, bool)>,
    pending: Vec<FilePathKey>,
}

pub(super) struct Startup {
    pub epoch: WorkspaceEpoch,
    pub guard: Guard,
}

pub(super) struct Restore {
    epoch: WorkspaceEpoch,
    remaining: VecDeque<EditorTab>,
    active_path: Option<PathBuf>,
    guard: Guard,
}

pub(super) struct PendingOpen {
    tab: EditorTab,
    epoch: WorkspaceEpoch,
    guard: Guard,
    started: Instant,
    accepted: bool,
}

impl PinaraWorkbench {
    pub(super) fn editor_session_guard(&self, cx: &App) -> Guard {
        let mut pending = self.pending_opens.keys().cloned().collect::<Vec<_>>();
        pending.sort();
        Guard {
            active: self.tab_strip.active_id(),
            documents: self
                .tab_strip
                .tabs()
                .iter()
                .filter_map(|record| {
                    let tab = self.tabs.get(&record.doc_id)?;
                    Some((
                        record.doc_id,
                        tab.meta.version,
                        tab.editor.entity().read(cx).selected_range(),
                        tab.editor.cursor_byte_offset(cx),
                        tab.editor.is_composing(cx),
                    ))
                })
                .collect(),
            pending,
        }
    }

    pub(super) fn advance_editor_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_editor_session_preferences();
        if !self.settings_ui.config_loaded || !self.editor_session.loaded {
            return;
        }
        if self
            .editor_session
            .in_flight
            .as_ref()
            .is_some_and(|pending| {
                pending.accepted
                    && !self
                        .pending_opens
                        .contains_key(&FilePathKey::from_path(&pending.tab.path))
            })
        {
            // A completed load without a matching tab failed in the ordinary document-open path.
            self.editor_session.in_flight = None;
        }
        if let Some(startup) = &self.editor_session.startup {
            if !self.settings_ui.config.restore_editor_tabs
                || startup.epoch != self.workspace_epoch
                || startup.guard != self.editor_session_guard(cx)
            {
                self.editor_session.startup = None;
            } else if self.workspace_root_ready_epoch == Some(self.workspace_epoch) {
                let matching_workspace = self
                    .workspace_root_path()
                    .zip(self.editor_session.state.workspace.as_deref())
                    .is_some_and(|(current, stored)| {
                        FilePathKey::from_path(current) == FilePathKey::from_path(stored)
                    });
                if matching_workspace && self.tabs.is_empty() && self.pending_opens.is_empty() {
                    self.editor_session.restore = Some(Restore {
                        epoch: self.workspace_epoch,
                        remaining: self.editor_session.state.tabs.clone().into(),
                        active_path: self.editor_session.state.active_path.clone(),
                        guard: self.editor_session_guard(cx),
                    });
                }
                self.editor_session.startup = None;
            } else if self.workspace.is_none() {
                self.editor_session.startup = None;
            }
        }
        if self
            .editor_session
            .in_flight
            .as_ref()
            .is_some_and(|pending| pending.started.elapsed() > IO_TIMEOUT)
        {
            self.editor_session.rejected_open = self
                .editor_session
                .in_flight
                .take()
                .map(|pending| FilePathKey::from_path(&pending.tab.path));
            self.editor_session.restore = None;
            self.report_warning(tr!("workbench.editor_session.restore_skipped").into());
            cx.notify();
        }
        let Some(restore) = self.editor_session.restore.as_ref() else {
            return;
        };
        if restore.epoch != self.workspace_epoch
            || !self.settings_ui.config.restore_editor_tabs
            || (self.editor_session.in_flight.is_none()
                && restore.guard != self.editor_session_guard(cx))
        {
            self.editor_session.restore = None;
            return;
        }
        if self.editor_session.in_flight.is_some() {
            return;
        }
        let next = self
            .editor_session
            .restore
            .as_mut()
            .and_then(|restore| restore.remaining.pop_front());
        if let Some(tab) = next {
            if self.tab_strip.find_by_path(&tab.path).is_some() {
                return;
            }
            self.editor_session.in_flight = Some(PendingOpen {
                tab: tab.clone(),
                epoch: self.workspace_epoch,
                guard: self.editor_session_guard(cx),
                started: Instant::now(),
                accepted: false,
            });
            self.open_path_with_encoding(tab.path, tab.encoding, window, cx);
        } else {
            let restore = self.editor_session.restore.take().unwrap();
            if let Some(id) = restore
                .active_path
                .as_deref()
                .and_then(|path| self.tab_strip.find_by_path(path))
            {
                self.activate_tab(id, window, cx);
            }
        }
    }

    /// Call once before applying each new-document result, including failures.
    pub(crate) fn accept_editor_session_open(&mut self, path: &Path, cx: &App) -> bool {
        if self.editor_session.rejected_open.as_ref() == Some(&FilePathKey::from_path(path)) {
            self.editor_session.rejected_open = None;
            return false;
        }
        let Some(pending) = self.editor_session.in_flight.as_ref() else {
            return true;
        };
        if FilePathKey::from_path(path) != FilePathKey::from_path(&pending.tab.path) {
            return true;
        }
        if let Some(navigation) = self.build_panel.diagnostics.pending_navigation.as_ref()
            && navigation.workspace_epoch == self.workspace_epoch
        {
            let same_target = navigation.target_key == FilePathKey::from_path(path);
            self.editor_session.in_flight = None;
            self.editor_session.restore = None;
            return same_target;
        }
        let accept = self.editor_session.restore.is_some()
            && pending.epoch == self.workspace_epoch
            && pending.started.elapsed() <= IO_TIMEOUT
            && self.settings_ui.config.restore_editor_tabs
            && pending.guard == self.editor_session_guard(cx);
        if accept {
            self.editor_session.in_flight.as_mut().unwrap().accepted = true;
        } else {
            self.editor_session.in_flight = None;
            self.editor_session.restore = None;
        }
        accept
    }

    pub(super) fn finish_editor_session_open(
        &mut self,
        document: DocumentId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get_mut(&document) else {
            return;
        };
        let Some(pending) = self.editor_session.in_flight.as_ref() else {
            return;
        };
        if FilePathKey::from_path(&tab.meta.path) != FilePathKey::from_path(&pending.tab.path) {
            return;
        }
        if !pending.accepted || tab.meta.is_dirty() || tab.editor.is_composing(cx) {
            return;
        }
        let pending = self.editor_session.in_flight.take().unwrap();
        tab.editor.set_manual_readonly(pending.tab.readonly, cx);
        tab.editor.jump_to_line_column(
            pending.tab.line.saturating_add(1),
            Some(pending.tab.column.saturating_add(1)),
            ColumnUnit::Char,
            window,
            cx,
        );
        let guard = self.editor_session_guard(cx);
        if let Some(restore) = self.editor_session.restore.as_mut() {
            restore.guard = guard;
        }
        let weak = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            let _ = weak.update(cx, |this, cx| this.advance_editor_session(window, cx));
        });
    }
}
