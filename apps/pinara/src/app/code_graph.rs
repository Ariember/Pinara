//! Sidebar project graph and editor call hierarchy share a modal and navigation state.
mod debug;
mod flow;
mod panel;
mod paths;
mod sequence;
mod view;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{AppContext as _, Context, Entity, FocusHandle, Subscription, WeakEntity, Window};
use pinara_core::code_graph::{
    BRANCH_PAGE, Branch, CallDirection, CallItem, CallNeighbor, CodeGraph, EdgeId, GraphLayout,
    GraphPoint, GraphView, NodeId,
};
use pinara_core::{
    DocumentId, FilePathKey, LspError, LspLifecycleStatus, LspPosition, LspPositionEncoding,
    LspSessionId, WorkspaceEpoch, lsp_language_id_for_path, tr,
};
use pinara_engine::lsp::{GraphAnchor, GraphProgress, LspServiceHandle, ProjectGraph};
use pinara_engine::process::CancelToken;

use super::{
    JumpTarget, OpenCodeGraph, OpenFolder, PinaraWorkbench, SettingsPage, ShowCallHierarchy,
};
pub(super) use panel::GraphPanel;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    Project,
    Editor(DocumentId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Recovery {
    Folder,
    Trust,
    Settings,
    Start,
    References,
    Refresh,
}

enum Start {
    Project {
        root: PathBuf,
        database: Option<PathBuf>,
        sources: Option<HashSet<FilePathKey>>,
    },
    Cursor(DocumentId, LspPosition),
    Blocked(String, Recovery),
    Waiting,
}

pub(super) struct GraphOverlay {
    panel: Entity<GraphPanel>,
    visible: bool,
    origin: Origin,
    epoch: WorkspaceEpoch,
    session: Option<LspSessionId>,
    target: Option<String>,
    build_target: Option<pinara_core::BuildTargetIdentity>,
    waiting: bool,
    active: bool,
    return_focus: Option<FocusHandle>,
    cancel: CancelToken,
}

impl Drop for GraphOverlay {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl PinaraWorkbench {
    pub(super) fn on_open_code_graph(
        &mut self,
        _: &OpenCodeGraph,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .code_graph
            .as_ref()
            .is_some_and(|graph| !graph.visible && graph.panel.read(cx).is_project_view())
        {
            self.return_to_code_graph(window, cx);
        } else {
            self.open_graph(Origin::Project, window, cx);
        }
    }

    pub(super) fn on_show_call_hierarchy(
        &mut self,
        _: &ShowCallHierarchy,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.tab_strip.active_id() else {
            self.report_warning(tr!("workbench.actions.refs_no_open_doc").into());
            cx.notify();
            return;
        };
        self.open_graph(Origin::Editor(doc), window, cx);
    }

    fn graph_start(&self, origin: Origin, cx: &Context<Self>) -> Start {
        let Some(workspace) = self.workspace.as_ref() else {
            return Start::Blocked(tr!("code_graph.need_project").into(), Recovery::Folder);
        };
        if !self.cmake_project.trust_state.is_trusted() {
            return Start::Blocked(tr!("code_graph.need_trust").into(), Recovery::Trust);
        }
        if !pinara_core::code_graph::is_local_graph_path(&workspace.root_path) {
            return Start::Blocked(tr!("code_graph.outside").into(), Recovery::Folder);
        }
        if !self.settings_ui.config.lsp_module_enabled {
            return Start::Blocked(tr!("code_graph.disabled").into(), Recovery::Settings);
        }
        let snapshot = self.lsp_state.service.snapshot();
        if self.lsp_state.status == LspLifecycleStatus::Starting {
            return Start::Waiting;
        }
        if !matches!(
            snapshot.status,
            LspLifecycleStatus::Ready | LspLifecycleStatus::Indexing
        ) || snapshot.workspace_id != Some(workspace.workspace_id)
            || snapshot.workspace_epoch != Some(self.workspace_epoch)
            || snapshot.session_id != self.lsp_state.active_session_id
            || snapshot.target_key != self.lsp_state.bound_target_key
        {
            return Start::Blocked(
                self.lsp_state
                    .unavailable_reason
                    .clone()
                    .or_else(|| self.lsp_state.last_error.clone())
                    .unwrap_or_else(|| tr!("code_graph.need_server").into()),
                Recovery::Start,
            );
        }
        if !snapshot.features.call_hierarchy_supported
            || !(snapshot.features.incoming_calls_supported
                || snapshot.features.outgoing_calls_supported)
        {
            let recovery =
                if snapshot.features.references_supported && self.tab_strip.active_id().is_some() {
                    Recovery::References
                } else {
                    Recovery::Settings
                };
            return Start::Blocked(tr!("code_graph.unsupported").into(), recovery);
        }
        match origin {
            Origin::Project => {
                if !snapshot.features.document_symbols_supported {
                    return Start::Blocked(
                        tr!("code_graph.symbols_unsupported").into(),
                        Recovery::Settings,
                    );
                }
                Start::Project {
                    root: workspace.root_path.clone(),
                    database: self.lsp_state.bound_compile_commands_dir.clone(),
                    sources: self.graph_target_sources(),
                }
            }
            Origin::Editor(id) => {
                let Some(tab) = self.tabs.get(&id) else {
                    return Start::Blocked(
                        LspError::UnsyncedDocument.to_string(),
                        Recovery::Refresh,
                    );
                };
                if self.ssh.files.contains_key(&id)
                    || tab.meta.is_untitled
                    || !workspace.contains_path(&tab.meta.path)
                {
                    return Start::Blocked(tr!("code_graph.outside").into(), Recovery::Folder);
                }
                if !tab.meta.encoding.is_utf8()
                    || lsp_language_id_for_path(&tab.meta.path).is_none()
                {
                    return Start::Blocked(
                        LspError::UnsyncedDocument.to_string(),
                        Recovery::Settings,
                    );
                }
                Start::Cursor(
                    id,
                    tab.editor
                        .cursor_lsp_position(snapshot.position_encoding, cx),
                )
            }
        }
    }

    /// CMake may put several executables in a single database. Include the selected
    /// executable's linked targets, using the File API's exact IDs and source paths.
    fn graph_target_sources(&self) -> Option<HashSet<FilePathKey>> {
        let model = self.cmake_project.file_api.as_ref()?;
        let database = self.lsp_state.bound_compile_commands_dir.as_ref()?;
        if FilePathKey::from_path(&model.build_dir) != FilePathKey::from_path(database) {
            return None;
        }
        let mut pending = vec![self.cmake_project.active_target_model()?];
        let mut visited = HashSet::new();
        let mut sources = HashSet::new();
        while let Some(target) = pending.pop() {
            if !visited.insert(&target.id) {
                continue;
            }
            sources.extend(target.sources.iter().map(|file| {
                FilePathKey::from_path(&pinara_core::normalize_lexical_path(
                    &model.source_dir.join(file),
                ))
            }));
            pending.extend(
                target
                    .dependency_ids
                    .iter()
                    .filter_map(|id| model.find_target(id)),
            );
        }
        Some(sources)
    }

    fn open_graph(&mut self, origin: Origin, window: &mut Window, cx: &mut Context<Self>) {
        let start = self.graph_start(origin, cx);
        let waiting = matches!(start, Start::Waiting);
        let active = !matches!(start, Start::Blocked(..));
        let return_focus = self
            .code_graph
            .take()
            .filter(|graph| graph.visible)
            .and_then(|mut graph| graph.return_focus.take())
            .or_else(|| window.focused(cx));
        let cancel = CancelToken::new();
        let wb = cx.entity().downgrade();
        let service = self.lsp_state.service.clone();
        let session = self.lsp_state.active_session_id;
        let root = self.workspace.as_ref().map(|ws| ws.root_path.clone());
        let target = self
            .lsp_state
            .bound_target
            .as_ref()
            .or(self.lsp_state.bound_preset.as_ref())
            .cloned()
            .or_else(|| root.as_ref()?.file_name()?.to_str().map(str::to_owned))
            .unwrap_or_default();
        let runtime = self.runtime.handle();
        let panel = cx.new(|cx| {
            GraphPanel::new(
                GraphContext {
                    wb,
                    service,
                    runtime,
                    root,
                    target,
                    conflicting_files: self.lsp_state.conflicting_files.len(),
                    session,
                    origin,
                    encoding: self.lsp_state.service.snapshot().position_encoding,
                    cancel: cancel.clone(),
                },
                start,
                window,
                cx,
            )
        });
        panel.read(cx).focus.clone().focus(window, cx);
        self.code_graph = Some(GraphOverlay {
            panel,
            origin,
            visible: true,
            waiting,
            active,
            epoch: self.workspace_epoch,
            session,
            target: self.lsp_state.bound_target_key.clone(),
            build_target: self.active_build_target_identity(),
            return_focus,
            cancel,
        });
        self.sync_graph_debug(cx);
        cx.notify();
    }

    pub(super) fn resume_waiting_graph(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(graph) = &self.code_graph
            && graph.waiting
            && graph.visible
        {
            self.open_graph(graph.origin, window, cx);
        }
    }

    pub(super) fn check_code_graph_session(&mut self) {
        if let Some(graph) = &self.code_graph
            && (graph.epoch != self.workspace_epoch
                || graph.session != self.lsp_state.active_session_id
                || graph.target != self.lsp_state.bound_target_key
                || graph.build_target != self.active_build_target_identity()
                || (graph.active
                    && (!self.lsp_state.status.is_active()
                        || !self.cmake_project.trust_state.is_trusted())))
        {
            self.code_graph = None;
        }
    }

    pub(super) fn invalidate_code_graph(&self, path: &Path, cx: &mut Context<Self>) {
        if let Some(graph) = &self.code_graph
            && (pinara_engine::watcher::is_firmware_source(path)
                || path.ends_with("compile_commands.json"))
        {
            graph.panel.update(cx, |panel, cx| panel.invalidate(cx));
        }
    }

    pub(super) fn close_graph_document(&mut self, id: DocumentId, cx: &mut Context<Self>) {
        if let Some(graph) = &self.code_graph {
            if graph.origin == Origin::Editor(id) {
                self.code_graph = None;
            } else if let Some(tab) = self.tabs.get(&id)
                && tab.meta.is_dirty()
            {
                self.invalidate_code_graph(&tab.meta.path, cx);
            }
        }
    }

    pub(super) fn is_code_graph_open(&self) -> bool {
        self.code_graph.as_ref().is_some_and(|graph| graph.visible)
    }

    pub(super) fn has_suspended_graph(&self) -> bool {
        self.code_graph.as_ref().is_some_and(|graph| !graph.visible)
    }

    /// Recheck after the navigator has finished asynchronously opening an unopened file.
    pub(super) fn graph_navigation_is_current(&self, panel: gpui_kit::EntityId) -> bool {
        self.code_graph.as_ref().is_some_and(|graph| {
            !graph.visible
                && graph.panel.entity_id() == panel
                && !graph.cancel.is_cancelled()
                && graph.session == self.lsp_state.active_session_id
                && graph.session == self.lsp_state.service.snapshot().session_id
                && graph.build_target == self.active_build_target_identity()
        })
    }

    pub(super) fn return_to_code_graph(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(graph) = &mut self.code_graph {
            graph.visible = true;
            graph.return_focus = window.focused(cx);
            graph.panel.read(cx).focus.clone().focus(window, cx);
            self.sync_graph_debug(cx);
            cx.notify();
        }
    }

    fn dismiss_graph(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(mut graph) = self.code_graph.take()
            && let Some(focus) = graph.return_focus.take()
        {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn render_code_graph(&self) -> Option<Entity<GraphPanel>> {
        self.code_graph
            .as_ref()
            .filter(|graph| graph.visible)
            .map(|graph| graph.panel.clone())
    }
}

struct GraphContext {
    wb: WeakEntity<PinaraWorkbench>,
    service: LspServiceHandle,
    runtime: tokio::runtime::Handle,
    root: Option<PathBuf>,
    target: String,
    conflicting_files: usize,
    session: Option<LspSessionId>,
    origin: Origin,
    encoding: LspPositionEncoding,
    cancel: CancelToken,
}
