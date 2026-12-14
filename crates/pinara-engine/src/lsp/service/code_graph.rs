//! Graph queries borrow the active session. Temporary buffers never enter the editor's
//! open-document list, diagnostics, or the set replayed when clangd restarts.
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use pinara_core::code_graph::{
    CallDirection, CallItem, CallNeighbor, CodeGraph, ControlFlow, FlowError, FunctionPosition,
    GraphLayout, GraphView, MAX_FLOW_NODES, parse_call_items, parse_call_neighbors,
    parse_function_positions,
};
use pinara_core::{
    DocumentId, FileEntryKind, FilePathKey, JsonRpcError, LspDocumentSyncState, LspError,
    LspOpenDocument, LspPosition, LspRequestKind, LspSessionId, TextEncoding,
    build_definition_params, parse_definition_response, relative_path_components,
    strip_windows_verbatim_prefix, tr,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::{
    ActiveSession, LspActorCommand, LspCommandSender, LspFeatureOutcome, LspServiceHandle,
};
use crate::cmake::file_api::RawCompileCommandEntry;
use crate::process::CancelToken;
use crate::workspace::{DirectoryScanOptions, scan_directory_shallow};

mod sequence;
pub use sequence::SequenceGraph;

const MAX_FILES: usize = 512;
const MAX_FUNCTIONS: usize = 4096;
pub(super) const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;
const FLOW_TIMEOUT: Duration = Duration::from_secs(10);
const SCAN_TIMEOUT: Duration = Duration::from_secs(120);

fn unavailable(message: &str) -> LspError {
    LspError::InvalidConfig {
        message: message.to_owned(),
    }
}

fn stale() -> LspError {
    unavailable(tr!("code_graph.stale"))
}

fn io(path: &Path, error: impl std::fmt::Display) -> LspError {
    LspError::Io {
        message: format!("{} · {error}", path.display()),
    }
}

fn cancelled() -> LspError {
    LspError::Cancelled {
        method: "callHierarchy".into(),
    }
}

pub(super) struct GraphDocument {
    id: DocumentId,
    session: LspSessionId,
    release: Option<LspCommandSender>,
}

impl Drop for GraphDocument {
    fn drop(&mut self) {
        if let Some(tx) = &self.release {
            let _ = tx.send(LspActorCommand::ReleaseGraphDocument {
                session_id: self.session,
                doc_id: self.id,
            });
        }
    }
}

impl ActiveSession {
    pub(super) async fn acquire_graph_document(
        &mut self,
        path: PathBuf,
        text: Option<String>,
        tx: &LspCommandSender,
    ) -> Result<Option<GraphDocument>, LspError> {
        let session = self.synchronizer.client().session_id();
        if relative_path_components(&self.workspace_root, &path).is_none() {
            return Err(unavailable(tr!("code_graph.outside")));
        }
        // Recheck on the actor even after a disk read. An editor might have opened in between.
        if let Some(id) = self.synchronizer.tracker().document_id_for_path(&path) {
            if !matches!(
                self.synchronizer.document_state(id),
                Some(LspDocumentSyncState::Synced { .. })
            ) {
                return Err(LspError::UnsyncedDocument);
            }
            let release = self.graph_documents.get_mut(&id).map(|users| {
                *users += 1;
                tx.clone()
            });
            return Ok(Some(GraphDocument {
                id,
                session,
                release,
            }));
        }
        let Some(text) = text else { return Ok(None) };
        // Editor IDs grow up from one. Never reuse a released ID for a late response.
        static NEXT_GRAPH_DOCUMENT: AtomicU64 = AtomicU64::new(u64::MAX);
        let id = DocumentId(NEXT_GRAPH_DOCUMENT.fetch_sub(1, Ordering::Relaxed));
        let doc = LspOpenDocument {
            document_id: id,
            path,
            encoding: TextEncoding::Utf8 { bom: false },
            document_version: 1,
            text,
            language_id_override: None,
        };
        let state = self.synchronizer.open_document(doc).await;
        if !matches!(state, Ok(LspDocumentSyncState::Synced { .. })) {
            self.close_graph_document(id).await;
            state?;
            return Err(LspError::UnsyncedDocument);
        }
        self.graph_documents.insert(id, 1);
        Ok(Some(GraphDocument {
            id,
            session,
            release: Some(tx.clone()),
        }))
    }

    pub(super) async fn release_graph_path(&mut self, path: &Path) {
        if let Some(id) = self.synchronizer.tracker().document_id_for_path(path)
            && self.graph_documents.contains_key(&id)
        {
            self.close_graph_document(id).await;
        }
    }

    pub(super) async fn close_graph_document(&mut self, id: DocumentId) {
        self.graph_documents.remove(&id);
        if let Err(err) = self.synchronizer.close_document(id).await {
            tracing::warn!(error = %err, "failed to close graph document");
        }
    }
}

#[derive(Debug, Clone)]
pub enum GraphAnchor {
    Editor(DocumentId),
    Project(PathBuf),
}

#[derive(Clone)]
pub struct CodeGraphQuery {
    service: LspServiceHandle,
    session: LspSessionId,
}

impl LspServiceHandle {
    pub fn code_graph(&self, session: LspSessionId) -> CodeGraphQuery {
        CodeGraphQuery {
            service: self.clone(),
            session,
        }
    }
}

impl CodeGraphQuery {
    async fn acquire(
        &self,
        path: &Path,
        text: Option<String>,
    ) -> Result<Option<GraphDocument>, LspError> {
        let (reply, response) = oneshot::channel();
        self.service
            .cmd_tx
            .send(LspActorCommand::AcquireGraphDocument {
                session_id: self.session,
                path: path.to_owned(),
                text,
                reply,
            })
            .map_err(|_| stale())?;
        response.await.map_err(|_| stale())?
    }

    async fn document(&self, path: &Path) -> Result<GraphDocument, LspError> {
        if let Some(doc) = self.acquire(path, None).await? {
            return Ok(doc);
        }
        let canonical = tokio::fs::canonicalize(path)
            .await
            .map_err(|e| io(path, e))?;
        if FilePathKey::from_path(&canonical) != FilePathKey::from_path(path) {
            return Err(io(path, tr!("code_graph.outside")));
        }
        let meta = tokio::fs::metadata(path).await.map_err(|e| io(path, e))?;
        if !meta.is_file() {
            return Err(io(path, tr!("code_graph.outside")));
        }
        if meta.len() > MAX_FILE_BYTES {
            return Err(io(path, tr!("code_graph.too_large")));
        }
        let raw = tokio::fs::read_to_string(path)
            .await
            .map_err(|e| io(path, e))?;
        let text = raw
            .trim_start_matches('\u{feff}')
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        self.acquire(path, Some(text)).await?.ok_or_else(stale)
    }

    async fn request(
        &self,
        id: DocumentId,
        kind: LspRequestKind,
        method: &'static str,
        params: impl FnOnce(&str, &str) -> Value + Send + 'static,
        cancel: &CancelToken,
    ) -> Result<Value, LspError> {
        let result = self
            .service
            .execute_feature_request(
                id,
                Some(self.session),
                kind,
                method,
                Box::new(params),
                None,
                Some(cancel.clone()),
            )
            .await?;
        match result {
            LspFeatureOutcome::Fresh { value, .. } => Ok(value),
            LspFeatureOutcome::Stale(_) => Err(stale()),
            LspFeatureOutcome::Unavailable
                if self.service.snapshot().session_id != Some(self.session) =>
            {
                Err(stale())
            }
            LspFeatureOutcome::Unavailable => Err(LspError::UnsyncedDocument),
        }
    }

    pub async fn prepare(
        &self,
        id: DocumentId,
        position: LspPosition,
        cancel: &CancelToken,
    ) -> Result<Vec<Arc<CallItem>>, LspError> {
        if !self.service.snapshot().features.call_hierarchy_supported {
            return Err(unavailable(tr!("code_graph.unsupported")));
        }
        let value = self
            .request(
                id,
                LspRequestKind::PrepareCallHierarchy,
                "textDocument/prepareCallHierarchy",
                move |uri, _| build_definition_params(uri, position),
                cancel,
            )
            .await?;
        parse_call_items(&value)
    }

    async fn symbols(
        &self,
        doc: &GraphDocument,
        path: &Path,
        cancel: &CancelToken,
    ) -> Result<Vec<FunctionPosition>, LspError> {
        let value = self
            .request(
                doc.id,
                LspRequestKind::DocumentSymbols,
                "textDocument/documentSymbol",
                |uri, _| json!({"textDocument": {"uri": uri}}),
                cancel,
            )
            .await?;
        parse_function_positions(&value, path)
    }

    /// Index-only neighbors can have a range covering just the identifier.
    /// Borrow the same synchronized buffer as the graph without opening a tab.
    pub async fn function_ranges(
        &self,
        path: &Path,
        cancel: &CancelToken,
    ) -> Result<Vec<FunctionPosition>, LspError> {
        let doc = self.document(path).await?;
        self.symbols(&doc, path, cancel).await
    }

    async fn calls(
        &self,
        id: DocumentId,
        item: Arc<CallItem>,
        direction: CallDirection,
        cancel: &CancelToken,
    ) -> Result<Vec<CallNeighbor>, LspError> {
        let (kind, method) = match direction {
            CallDirection::Incoming => {
                (LspRequestKind::IncomingCalls, "callHierarchy/incomingCalls")
            }
            CallDirection::Outgoing => {
                (LspRequestKind::OutgoingCalls, "callHierarchy/outgoingCalls")
            }
        };
        let value = self
            .request(id, kind, method, move |_, _| item.params(), cancel)
            .await?;
        parse_call_neighbors(&value, direction)
    }

    /// The stamp belongs to the root document, even when expanding an unopened child.
    pub async fn neighbors(
        &self,
        anchor: &GraphAnchor,
        item: Arc<CallItem>,
        direction: CallDirection,
        cancel: &CancelToken,
    ) -> Result<Vec<CallNeighbor>, LspError> {
        let lease;
        let id = match anchor {
            GraphAnchor::Editor(id) => *id,
            GraphAnchor::Project(path) => {
                lease = self.document(path).await?;
                lease.id
            }
        };
        self.calls(id, item, direction, cancel).await
    }

    /// Capture the committed source on the actor in the same turn as the
    /// request stamp. A disk reread could lose edits or mix two versions.
    async fn ast_source(
        &self,
        id: DocumentId,
        selection: pinara_core::LspRange,
        cancel: &CancelToken,
    ) -> Result<(Value, String), LspError> {
        let (send, source) = oneshot::channel();
        let ast = self
            .request(
                id,
                LspRequestKind::Ast,
                "textDocument/ast",
                move |uri, text| {
                    let _ = send.send(text.to_owned());
                    json!({"textDocument": {"uri": uri}, "range": selection})
                },
                cancel,
            )
            .await?;
        Ok((ast, source.await.map_err(|_| stale())?))
    }

    /// Inspect the selected declaration first. clangd's definition command
    /// can toggle from a definition back to its prototype, so only follow it
    /// when the original AST does not contain a body.
    pub async fn control_flow(
        &self,
        item: &CallItem,
        cancel: &CancelToken,
    ) -> Result<FunctionFlow, LspError> {
        let deadline = Instant::now() + FLOW_TIMEOUT;
        let timeout = || LspError::Timeout {
            method: "textDocument/ast".into(),
            timeout_ms: FLOW_TIMEOUT.as_millis() as u64,
        };
        let analyze = async {
            let snapshot = self.service.snapshot();
            if snapshot.session_id != Some(self.session) {
                return Err(stale());
            }
            if !snapshot.features.ast_supported {
                return Err(unavailable(tr!("code_graph.flow_unavailable")));
            }
            let mut path = item.path.clone();
            let mut selection = item.selection;
            let mut followed = false;
            loop {
                let document = self.document(&path).await?;
                let (ast, source) = self.ast_source(document.id, selection, cancel).await?;
                let result = ControlFlow::from_ast(
                    &ast,
                    selection,
                    &source,
                    snapshot.position_encoding,
                    || cancel.is_cancelled() || Instant::now() >= deadline,
                );
                match result {
                    Ok(graph) => {
                        let layout = graph.layout();
                        return Ok(FunctionFlow {
                            path,
                            graph,
                            layout,
                        });
                    }
                    Err(FlowError::NoBody)
                        if !followed && snapshot.features.definition_supported => {}
                    Err(FlowError::NoBody) => {
                        return Err(unavailable(tr!("code_graph.flow_no_body")));
                    }
                    Err(FlowError::Unsupported) => {
                        return Err(unavailable(tr!("code_graph.flow_unsupported")));
                    }
                    Err(FlowError::Invalid) => {
                        return Err(LspError::InvalidMessage {
                            message: tr!("code_graph.flow_invalid").into(),
                        });
                    }
                    Err(FlowError::Limit) => {
                        return Err(unavailable(&tr!(
                            "code_graph.flow_limit",
                            limit = MAX_FLOW_NODES
                        )));
                    }
                    Err(FlowError::Interrupted) if cancel.is_cancelled() => return Err(cancelled()),
                    Err(FlowError::Interrupted) => return Err(timeout()),
                }
                let value = self
                    .request(
                        document.id,
                        LspRequestKind::Definition,
                        "textDocument/definition",
                        move |uri, _| build_definition_params(uri, selection.start),
                        cancel,
                    )
                    .await?;
                let mut links = parse_definition_response(&value)?;
                let Some(target) = links.pop().filter(|_| links.is_empty()) else {
                    return Err(unavailable(tr!("code_graph.flow_no_body")));
                };
                path = target
                    .target_path
                    .filter(|p| pinara_core::code_graph::is_local_graph_path(p))
                    .map(|p| pinara_core::normalize_lexical_path(&p))
                    .ok_or_else(|| unavailable(tr!("code_graph.outside")))?;
                selection = target.target_selection_range;
                if selection.start >= selection.end
                    || (selection == item.selection && path == item.path)
                {
                    return Err(unavailable(tr!("code_graph.flow_no_body")));
                }
                followed = true;
            }
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(cancelled()),
            result = tokio::time::timeout_at(deadline, analyze) => result.unwrap_or_else(|_| Err(timeout())),
        }
    }

    pub async fn project(
        &self,
        root: &Path,
        database_dir: Option<&Path>,
        target_sources: Option<&HashSet<FilePathKey>>,
        cancel: &CancelToken,
        mut progress: impl FnMut(GraphProgress),
    ) -> Result<ProjectGraph, LspError> {
        let deadline = Instant::now() + SCAN_TIMEOUT;
        let timeout = || LspError::Timeout {
            method: "callHierarchy".into(),
            timeout_ms: SCAN_TIMEOUT.as_millis() as u64,
        };
        let scan = async {
            let snapshot = self.service.snapshot();
            if snapshot.session_id != Some(self.session) {
                return Err(stale());
            }
            if !snapshot.features.call_hierarchy_supported {
                return Err(unavailable(tr!("code_graph.unsupported")));
            }
            if !snapshot.features.document_symbols_supported {
                return Err(unavailable(tr!("code_graph.symbols_unsupported")));
            }
            let (files, mut limited) = sources(root, database_dir, target_sources, cancel).await?;
            if files.is_empty() {
                return Err(unavailable(tr!("code_graph.no_source")));
            }
            let mut graph = CodeGraph::default();
            let mut failures = Vec::new();
            let mut anchor = None;
            let mut last_update = Instant::now();
            progress(GraphProgress::Sources(0, files.len()));
            // Prepare all definitions before asking the index about outgoing edges.
            // This also warms clangd's dynamic index for projects without a compilation database.
            'files: for (i, path) in files.iter().enumerate() {
                if cancel.is_cancelled() {
                    return Err(cancelled());
                }
                let read = async {
                    let doc = self.document(path).await?;
                    let symbols = self.symbols(&doc, path, cancel).await?;
                    Ok::<_, LspError>((doc, symbols))
                }
                .await;
                let (doc, symbols) = match read {
                    Ok(value) => value,
                    Err(err) if recoverable(&err) => {
                        failures.push(if matches!(err, LspError::Io { .. }) {
                            err.to_string()
                        } else {
                            format!("{} · {err}", path.display())
                        });
                        continue;
                    }
                    Err(err) => return Err(err),
                };
                let doc_id = doc.id;
                if anchor.is_none() {
                    anchor = Some((path.clone(), doc));
                }
                for symbol in symbols {
                    match self.prepare(doc_id, symbol.position, cancel).await {
                        Ok(items) => {
                            for item in items {
                                if graph.nodes().len() >= MAX_FUNCTIONS {
                                    limited = true;
                                    break 'files;
                                }
                                graph.insert(item, symbol.signature.clone());
                            }
                        }
                        Err(err) if recoverable(&err) => {
                            failures.push(format!("{} · {err}", path.display()));
                        }
                        Err(err) => return Err(err),
                    }
                }
                if last_update.elapsed() >= Duration::from_millis(80) {
                    progress(GraphProgress::Sources(i + 1, files.len()));
                    last_update = Instant::now();
                }
            }
            let Some((path, doc)) = anchor else {
                return Err(LspError::Io {
                    message: failures
                        .into_iter()
                        .next()
                        .unwrap_or_else(|| tr!("code_graph.no_source").to_owned()),
                });
            };
            let count = graph.nodes().len();
            let mut direction = if snapshot.features.outgoing_calls_supported {
                CallDirection::Outgoing
            } else if snapshot.features.incoming_calls_supported {
                CallDirection::Incoming
            } else {
                return Err(unavailable(tr!("code_graph.unsupported")));
            };
            progress(GraphProgress::Relations(0, count));
            for id in 0..count {
                if cancel.is_cancelled() {
                    return Err(cancelled());
                }
                let item = graph.nodes()[id].item.clone();
                let mut result = self.calls(doc.id, item.clone(), direction, cancel).await;
                if direction == CallDirection::Outgoing
                    && matches!(
                        result,
                        Err(LspError::RpcError {
                            code: JsonRpcError::METHOD_NOT_FOUND,
                            ..
                        })
                    )
                    && self.service.snapshot().features.incoming_calls_supported
                {
                    direction = CallDirection::Incoming;
                    result = self.calls(doc.id, item.clone(), direction, cancel).await;
                }
                match result {
                    Ok(calls) => graph.connect((id, direction), calls),
                    Err(err) if recoverable(&err) => {
                        failures.push(format!("{} · {err}", item.name))
                    }
                    Err(err) => return Err(err),
                }
                if last_update.elapsed() >= Duration::from_millis(80) {
                    progress(GraphProgress::Relations(id + 1, count));
                    last_update = Instant::now();
                }
            }
            if count > 0 {
                progress(GraphProgress::Relations(count, count));
            }
            drop(doc);
            let layout = graph
                .layout(&GraphView::default(), || {
                    cancel.is_cancelled() || Instant::now() >= deadline
                })
                .ok_or_else(|| {
                    if cancel.is_cancelled() {
                        cancelled()
                    } else {
                        timeout()
                    }
                })?;
            Ok(ProjectGraph {
                graph,
                layout,
                anchor: GraphAnchor::Project(path),
                limited,
                failures,
            })
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(cancelled()),
            result = tokio::time::timeout_at(deadline, scan) => result.unwrap_or_else(|_| Err(timeout())),
        }
    }
}

fn recoverable(error: &LspError) -> bool {
    match error {
        LspError::RpcError { code, .. } => *code != JsonRpcError::METHOD_NOT_FOUND,
        LspError::Io { .. } | LspError::InvalidMessage { .. } | LspError::Timeout { .. } => true,
        LspError::UnsyncedDocument => true,
        _ => false,
    }
}

#[derive(Debug, Clone, Copy)]
pub enum GraphProgress {
    Sources(usize, usize),
    Relations(usize, usize),
}

#[derive(Debug)]
pub struct FunctionFlow {
    pub path: PathBuf,
    pub graph: ControlFlow,
    pub layout: GraphLayout,
}

#[derive(Debug)]
pub struct ProjectGraph {
    pub graph: CodeGraph,
    pub layout: GraphLayout,
    pub anchor: GraphAnchor,
    pub limited: bool,
    pub failures: Vec<String>,
}

fn translation_unit(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "c" | "cc" | "cpp" | "cxx"
            )
        })
}

async fn sources(
    root: &Path,
    database_dir: Option<&Path>,
    target: Option<&HashSet<FilePathKey>>,
    cancel: &CancelToken,
) -> Result<(Vec<PathBuf>, bool), LspError> {
    if !pinara_core::code_graph::is_local_graph_path(root)
        || database_dir.is_some_and(|dir| !pinara_core::code_graph::is_local_graph_path(dir))
    {
        return Err(unavailable(tr!("code_graph.outside")));
    }
    let root = strip_windows_verbatim_prefix(
        &tokio::fs::canonicalize(root)
            .await
            .map_err(|e| io(root, e))?,
    );
    let mut files = Vec::new();
    let mut limited = false;
    if let Some(dir) = database_dir {
        let path = dir.join("compile_commands.json");
        let data = tokio::fs::read(&path).await.map_err(|e| io(&path, e))?;
        let entries: Vec<RawCompileCommandEntry> =
            serde_json::from_slice(&data).map_err(|e| io(&path, e))?;
        let mut seen = HashSet::new();
        for entry in entries {
            if cancel.is_cancelled() {
                return Err(cancelled());
            }
            let file = pinara_core::normalize_lexical_path(&entry.source());
            if !translation_unit(&file) || relative_path_components(&root, &file).is_none() {
                continue;
            }
            let key = FilePathKey::from_path(&file);
            if target.is_some_and(|s| !s.contains(&key)) || !seen.insert(key) {
                continue;
            }
            if files.len() == MAX_FILES {
                limited = true;
                break;
            }
            files.push(file);
        }
    } else {
        let mut dirs = vec![root.clone()];
        let mut seen_dirs = HashSet::new();
        'walk: while let Some(dir) = dirs.pop() {
            if !seen_dirs.insert(FilePathKey::from_path(&dir)) {
                continue;
            }
            let listing = scan_directory_shallow(
                dir.clone(),
                DirectoryScanOptions::default(),
                cancel.clone(),
            )
            .await
            .map_err(|e| io(&dir, e))?;
            limited |= listing.truncated;
            for entry in listing.entries {
                if entry.kind == FileEntryKind::Directory {
                    let meta = tokio::fs::symlink_metadata(&entry.path)
                        .await
                        .map_err(|e| io(&entry.path, e))?;
                    if !meta.file_type().is_symlink() {
                        let path = tokio::fs::canonicalize(&entry.path)
                            .await
                            .map_err(|e| io(&entry.path, e))?;
                        if relative_path_components(&root, &path).is_some() {
                            dirs.push(strip_windows_verbatim_prefix(&path));
                        }
                    }
                } else if translation_unit(&entry.path) {
                    if files.len() == MAX_FILES {
                        limited = true;
                        break 'walk;
                    }
                    files.push(entry.path);
                }
            }
        }
    }
    files.sort_by_key(|path| {
        (
            path.file_stem().is_none_or(|s| s != "main"),
            FilePathKey::from_path(path),
        )
    });
    Ok((files, limited))
}
