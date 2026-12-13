use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use pinara_core::{
    DocumentId, JsonRpcError, LspCompletionList, LspCompletionTriggerKind, LspDocumentStamp,
    LspDocumentSyncState, LspError, LspFreshnessVerdict, LspHover, LspInitializeSummary,
    LspLifecycleStatus, LspLocationLink, LspOpenDocument, LspPosition, LspPositionEncoding,
    LspProcessConfig, LspPublishDiagnosticsParams, LspRequestKind, LspServerFeatureCapabilities,
    LspSessionId, LspWorkDoneProgress, ProcessExitStatus, TextByteEdit, TextEncoding,
    WorkspaceEpoch, WorkspaceId, build_completion_params, build_definition_params,
    build_hover_params, build_references_params, parse_completion_response,
    parse_definition_response, parse_hover_response, parse_publish_diagnostics_params,
    parse_references_response, parse_work_done_progress,
};
use serde_json::Value;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot};

use crate::lsp::client::{LspClient, LspServerEvent, wait_for_cancel};
use crate::lsp::sync::{LspDocumentSynchronizer, LspInFlightDocumentRequest, LspValidatedResponse};
use crate::process::CancelToken;

mod code_graph;
mod command_queue;
pub use code_graph::{
    CodeGraphQuery, FunctionFlow, GraphAnchor, GraphProgress, ProjectGraph, SequenceGraph,
};

use command_queue::{LspCommandReceiver, LspCommandSender, command_channel};

const SERVICE_EVENT_CAPACITY: usize = 1024;
const CLIENT_NAME: &str = "Pinara";
const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Non-blocking snapshot of the active language service session for instant UI reads (zero I/O).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspSessionSnapshot {
    pub session_id: Option<LspSessionId>,
    pub workspace_id: Option<WorkspaceId>,
    pub workspace_epoch: Option<WorkspaceEpoch>,
    pub status: LspLifecycleStatus,
    pub position_encoding: LspPositionEncoding,
    pub features: LspServerFeatureCapabilities,
    pub server_name: Option<String>,
    pub server_version: Option<String>,
    pub target_key: Option<String>,
    pub active_indexing_tokens: usize,
}

impl Default for LspSessionSnapshot {
    fn default() -> Self {
        Self {
            session_id: None,
            workspace_id: None,
            workspace_epoch: None,
            status: LspLifecycleStatus::SyntaxHighlightOnly,
            position_encoding: LspPositionEncoding::Utf16,
            features: LspServerFeatureCapabilities::default(),
            server_name: None,
            server_version: None,
            target_key: None,
            active_indexing_tokens: 0,
        }
    }
}

/// Parameters required to start or rebind a language server session.
#[derive(Debug, Clone)]
pub struct LspStartSessionRequest {
    pub session_id: LspSessionId,
    pub workspace_id: WorkspaceId,
    pub workspace_epoch: WorkspaceEpoch,
    pub workspace_root: PathBuf,
    pub config: LspProcessConfig,
    pub target_key: Option<String>,
    pub preferred_encodings: Vec<LspPositionEncoding>,
}

/// Typed result of an async LSP feature request (`completion`, `hover`, `definition`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LspFeatureOutcome<T> {
    Fresh {
        value: T,
        encoding: LspPositionEncoding,
        session_id: LspSessionId,
    },
    Stale(LspFreshnessVerdict),
    Unavailable,
}

/// Typed events emitted asynchronously by `LspService` for workbench / UI consumption.
#[derive(Debug, Clone)]
pub enum LspServiceEvent {
    LifecycleChanged {
        session_id: LspSessionId,
        workspace_id: WorkspaceId,
        workspace_epoch: WorkspaceEpoch,
        status: LspLifecycleStatus,
        detail: Option<String>,
    },
    Initialized {
        session_id: LspSessionId,
        workspace_id: WorkspaceId,
        workspace_epoch: WorkspaceEpoch,
        summary: LspInitializeSummary,
        target_key: Option<String>,
        resynced_documents: usize,
    },
    IndexingProgress {
        session_id: LspSessionId,
        workspace_id: WorkspaceId,
        workspace_epoch: WorkspaceEpoch,
        active_tokens: usize,
        message: Option<String>,
    },
    DiagnosticsPublished {
        session_id: LspSessionId,
        workspace_id: WorkspaceId,
        workspace_epoch: WorkspaceEpoch,
        target_key: Option<String>,
        params: LspPublishDiagnosticsParams,
        encoding: LspPositionEncoding,
    },
    StderrChunk {
        session_id: LspSessionId,
        workspace_id: WorkspaceId,
        workspace_epoch: WorkspaceEpoch,
        text: String,
        has_gaps: bool,
    },
    ServerCrashed {
        session_id: LspSessionId,
        workspace_id: WorkspaceId,
        workspace_epoch: WorkspaceEpoch,
        status: ProcessExitStatus,
        detail: String,
    },
}

struct DispatchedFeatureRequest {
    session_id: LspSessionId,
    encoding: LspPositionEncoding,
    in_flight: LspInFlightDocumentRequest,
}

// The second argument is the committed text that begin_request flushes before
// dispatch. Only range-based AST analysis retains it for the matching response.
type ParamsBuilder = Box<dyn FnOnce(&str, &str) -> Value + Send>;

// The editor supplies a cheap immutable rope clone. Only the actor materializes
// the latest snapshot, after the queue has coalesced superseded revisions.
struct PendingText {
    read: Box<dyn FnOnce() -> String + Send>,
    following: Vec<TextByteEdit>,
}

impl PendingText {
    fn new(read: impl FnOnce() -> String + Send + 'static) -> Self {
        Self {
            read: Box::new(read),
            following: Vec::new(),
        }
    }

    fn resolve(self) -> String {
        let mut text = (self.read)();
        pinara_core::lsp_sync::apply_byte_edits_with_fallback(&mut text, &self.following, None);
        text
    }
}

impl From<String> for PendingText {
    fn from(text: String) -> Self {
        Self::new(move || text)
    }
}

enum LspActorCommand {
    StartSession {
        req: Box<LspStartSessionRequest>,
        cancel: CancelToken,
    },
    StartupCompleted {
        generation: u64,
        req: Box<LspStartSessionRequest>,
        outcome: Result<
            (
                LspClient,
                mpsc::Receiver<LspServerEvent>,
                LspInitializeSummary,
            ),
            LspError,
        >,
    },
    StopSession {
        clear_documents: bool,
        reply: Option<oneshot::Sender<()>>,
    },
    OpenDocument {
        doc: LspOpenDocument,
    },
    ApplyByteEdits {
        doc_id: DocumentId,
        new_doc_version: u64,
        edits: Vec<TextByteEdit>,
        authoritative_snapshot: Option<PendingText>,
    },
    ApplyFullTextChange {
        doc_id: DocumentId,
        new_doc_version: u64,
        full_text: PendingText,
    },
    SaveDocument {
        doc_id: DocumentId,
        saved_version: u64,
        is_composing: bool,
    },
    CloseDocument {
        doc_id: DocumentId,
    },
    UpdateDocumentIdentity {
        doc_id: DocumentId,
        new_path: PathBuf,
        new_encoding: TextEncoding,
        new_doc_version: u64,
        latest_committed_text: String,
        language_id_override: Option<String>,
    },
    AcquireGraphDocument {
        session_id: LspSessionId,
        path: PathBuf,
        text: Option<String>,
        reply: oneshot::Sender<Result<Option<code_graph::GraphDocument>, LspError>>,
    },
    ReleaseGraphDocument {
        session_id: LspSessionId,
        doc_id: DocumentId,
    },
    DispatchFeature {
        doc_id: DocumentId,
        expected_session: Option<LspSessionId>,
        kind: LspRequestKind,
        method: &'static str,
        params_builder: ParamsBuilder,
        timeout: Option<Duration>,
        cancel: Option<CancelToken>,
        reply: oneshot::Sender<Result<Option<DispatchedFeatureRequest>, LspError>>,
    },
    ValidateResponse {
        session_id: LspSessionId,
        stamp: LspDocumentStamp,
        result: Result<Value, LspError>,
        reply: oneshot::Sender<LspValidatedResponse>,
    },
    ShutdownService,
}

struct ActiveSession {
    workspace_root: PathBuf,
    synchronizer: LspDocumentSynchronizer,
    graph_documents: HashMap<DocumentId, usize>,
    summary: LspInitializeSummary,
    target_key: Option<String>,
    event_rx: mpsc::Receiver<LspServerEvent>,
    active_progress_tokens: HashMap<String, Option<String>>,
    stopping: bool,
    cancel: CancelToken,
}

struct StartupInFlight {
    generation: u64,
    session_id: LspSessionId,
    workspace_id: WorkspaceId,
    workspace_epoch: WorkspaceEpoch,
    cancel: CancelToken,
}

struct CancelOnDrop(CancelToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Clonable async handle to the background `LspService` actor (zero GPUI dependency).
///
/// Guarantees:
/// - FIFO wire ordering of document commands and feature requests, with pending edits coalesced
///   within each uninterrupted sequence of edits;
/// - Non-blocking `snapshot()` reads safe for UI callbacks (zero `block_on`);
/// - Automatic handling of `window/workDoneProgress/create` and `$/progress` indexing states;
/// - Freshness validation for `publishDiagnostics`, `completion`, `hover`, and `definition`;
/// - Retention of all open in-memory documents across crashes/restarts so unsaved edits are
///   faithfully resynchronized on restart.
#[derive(Clone)]
pub struct LspServiceHandle {
    cmd_tx: LspCommandSender,
    snapshot: Arc<RwLock<LspSessionSnapshot>>,
    request_timeout: Arc<RwLock<Duration>>,
    shutdown: Arc<CancelOnDrop>,
    session_cancel: Arc<RwLock<CancelToken>>,
}

/// Background LSP session & feature service spawned on `EngineRuntime`.
pub struct LspService;

impl LspService {
    pub fn spawn(runtime: &Handle) -> (LspServiceHandle, mpsc::Receiver<LspServiceEvent>) {
        let (cmd_tx, cmd_rx) = command_channel();
        let (event_tx, event_rx) = mpsc::channel(SERVICE_EVENT_CAPACITY);
        let snapshot = Arc::new(RwLock::new(LspSessionSnapshot::default()));
        let shutdown = Arc::new(CancelOnDrop(CancelToken::new()));
        let request_timeout = Arc::new(RwLock::new(Duration::from_secs(
            pinara_core::DEFAULT_LSP_REQUEST_TIMEOUT_SECS,
        )));

        let actor_cmd_tx = cmd_tx.clone();
        let actor_snapshot = Arc::clone(&snapshot);
        let actor_runtime = runtime.clone();
        runtime.spawn(run_lsp_service_actor(
            cmd_rx,
            actor_cmd_tx,
            event_tx,
            actor_snapshot,
            actor_runtime,
            shutdown.0.clone(),
        ));

        (
            LspServiceHandle {
                cmd_tx,
                snapshot,
                request_timeout,
                shutdown,
                session_cancel: Arc::new(RwLock::new(CancelToken::new())),
            },
            event_rx,
        )
    }
}

impl LspServiceHandle {
    /// Non-blocking snapshot of current LSP lifecycle status, negotiated encoding, and capabilities.
    pub fn snapshot(&self) -> LspSessionSnapshot {
        self.snapshot.read().expect("lsp snapshot rwlock").clone()
    }

    pub fn start_session(&self, req: LspStartSessionRequest) {
        *self.request_timeout.write().expect("lsp timeout rwlock") = req.config.request_timeout;
        let mut cancel = self
            .session_cancel
            .write()
            .expect("lsp cancellation rwlock");
        cancel.cancel();
        *cancel = CancelToken::new();
        let _ = self.cmd_tx.send(LspActorCommand::StartSession {
            req: Box::new(req),
            cancel: cancel.clone(),
        });
    }

    pub fn stop_session_nowait(&self) {
        self.session_cancel
            .read()
            .expect("lsp cancellation rwlock")
            .cancel();
        let _ = self.cmd_tx.send(LspActorCommand::StopSession {
            clear_documents: false,
            reply: None,
        });
    }

    pub async fn stop_session(&self) {
        self.session_cancel
            .read()
            .expect("lsp cancellation rwlock")
            .cancel();
        let (tx, rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(LspActorCommand::StopSession {
                clear_documents: false,
                reply: Some(tx),
            })
            .is_ok()
        {
            let _ = rx.await;
        }
    }

    pub fn reset_for_workspace_nowait(&self) {
        self.session_cancel
            .read()
            .expect("lsp cancellation rwlock")
            .cancel();
        let _ = self.cmd_tx.send(LspActorCommand::StopSession {
            clear_documents: true,
            reply: None,
        });
    }

    pub async fn reset_for_workspace(&self) {
        self.session_cancel
            .read()
            .expect("lsp cancellation rwlock")
            .cancel();
        let (tx, rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(LspActorCommand::StopSession {
                clear_documents: true,
                reply: Some(tx),
            })
            .is_ok()
        {
            let _ = rx.await;
        }
    }

    pub fn open_document(&self, doc: LspOpenDocument) {
        let _ = self.cmd_tx.send(LspActorCommand::OpenDocument { doc });
    }

    pub fn apply_byte_edits(
        &self,
        doc_id: DocumentId,
        new_doc_version: u64,
        edits: Vec<TextByteEdit>,
        authoritative_snapshot: Option<String>,
    ) {
        let _ = self.cmd_tx.send(LspActorCommand::ApplyByteEdits {
            doc_id,
            new_doc_version,
            edits,
            authoritative_snapshot: authoritative_snapshot.map(Into::into),
        });
    }

    pub fn apply_edits_with_snapshot(
        &self,
        doc_id: DocumentId,
        new_doc_version: u64,
        edits: Vec<TextByteEdit>,
        snapshot: impl FnOnce() -> String + Send + 'static,
    ) {
        let _ = self.cmd_tx.send(LspActorCommand::ApplyByteEdits {
            doc_id,
            new_doc_version,
            edits,
            authoritative_snapshot: Some(PendingText::new(snapshot)),
        });
    }

    pub fn apply_full_text_change(
        &self,
        doc_id: DocumentId,
        new_doc_version: u64,
        full_text: String,
    ) {
        let _ = self.cmd_tx.send(LspActorCommand::ApplyFullTextChange {
            doc_id,
            new_doc_version,
            full_text: full_text.into(),
        });
    }

    pub fn save_document(&self, doc_id: DocumentId, saved_version: u64, is_composing: bool) {
        let _ = self.cmd_tx.send(LspActorCommand::SaveDocument {
            doc_id,
            saved_version,
            is_composing,
        });
    }

    pub fn close_document(&self, doc_id: DocumentId) {
        let _ = self.cmd_tx.send(LspActorCommand::CloseDocument { doc_id });
    }

    pub fn update_document_identity(
        &self,
        doc_id: DocumentId,
        new_path: PathBuf,
        new_encoding: TextEncoding,
        new_doc_version: u64,
        latest_committed_text: String,
        language_id_override: Option<String>,
    ) {
        let _ = self.cmd_tx.send(LspActorCommand::UpdateDocumentIdentity {
            doc_id,
            new_path,
            new_encoding,
            new_doc_version,
            latest_committed_text,
            language_id_override,
        });
    }

    pub fn shutdown_nowait(&self) {
        self.shutdown.0.cancel();
        let _ = self.cmd_tx.send(LspActorCommand::ShutdownService);
    }

    pub async fn request_completion(
        &self,
        doc_id: DocumentId,
        position: LspPosition,
        trigger_kind: LspCompletionTriggerKind,
        trigger_character: Option<String>,
        timeout: Option<Duration>,
        cancel: Option<CancelToken>,
    ) -> Result<LspFeatureOutcome<LspCompletionList>, LspError> {
        let raw = self
            .execute_feature_request(
                doc_id,
                None,
                LspRequestKind::Completion,
                "textDocument/completion",
                Box::new(move |uri, _| {
                    build_completion_params(
                        uri,
                        position,
                        trigger_kind,
                        trigger_character.as_deref(),
                    )
                }),
                timeout,
                cancel,
            )
            .await?;

        match raw {
            LspFeatureOutcome::Fresh {
                value,
                encoding,
                session_id,
            } => Ok(LspFeatureOutcome::Fresh {
                value: parse_completion_response(&value)?,
                encoding,
                session_id,
            }),
            LspFeatureOutcome::Stale(v) => Ok(LspFeatureOutcome::Stale(v)),
            LspFeatureOutcome::Unavailable => Ok(LspFeatureOutcome::Unavailable),
        }
    }

    pub async fn request_hover(
        &self,
        doc_id: DocumentId,
        position: LspPosition,
        timeout: Option<Duration>,
        cancel: Option<CancelToken>,
    ) -> Result<LspFeatureOutcome<Option<LspHover>>, LspError> {
        let raw = self
            .execute_feature_request(
                doc_id,
                None,
                LspRequestKind::Hover,
                "textDocument/hover",
                Box::new(move |uri, _| build_hover_params(uri, position)),
                timeout,
                cancel,
            )
            .await?;

        match raw {
            LspFeatureOutcome::Fresh {
                value,
                encoding,
                session_id,
            } => Ok(LspFeatureOutcome::Fresh {
                value: parse_hover_response(&value)?,
                encoding,
                session_id,
            }),
            LspFeatureOutcome::Stale(v) => Ok(LspFeatureOutcome::Stale(v)),
            LspFeatureOutcome::Unavailable => Ok(LspFeatureOutcome::Unavailable),
        }
    }

    pub async fn request_definition(
        &self,
        doc_id: DocumentId,
        position: LspPosition,
        timeout: Option<Duration>,
        cancel: Option<CancelToken>,
    ) -> Result<LspFeatureOutcome<Vec<LspLocationLink>>, LspError> {
        let raw = self
            .execute_feature_request(
                doc_id,
                None,
                LspRequestKind::Definition,
                "textDocument/definition",
                Box::new(move |uri, _| build_definition_params(uri, position)),
                timeout,
                cancel,
            )
            .await?;

        match raw {
            LspFeatureOutcome::Fresh {
                value,
                encoding,
                session_id,
            } => Ok(LspFeatureOutcome::Fresh {
                value: parse_definition_response(&value)?,
                encoding,
                session_id,
            }),
            LspFeatureOutcome::Stale(v) => Ok(LspFeatureOutcome::Stale(v)),
            LspFeatureOutcome::Unavailable => Ok(LspFeatureOutcome::Unavailable),
        }
    }

    pub async fn request_references(
        &self,
        doc_id: DocumentId,
        position: LspPosition,
        include_declaration: bool,
        timeout: Option<Duration>,
        cancel: Option<CancelToken>,
    ) -> Result<LspFeatureOutcome<Vec<LspLocationLink>>, LspError> {
        let raw = self
            .execute_feature_request(
                doc_id,
                None,
                LspRequestKind::References,
                "textDocument/references",
                Box::new(move |uri, _| build_references_params(uri, position, include_declaration)),
                timeout,
                cancel,
            )
            .await?;

        match raw {
            LspFeatureOutcome::Fresh {
                value,
                encoding,
                session_id,
            } => Ok(LspFeatureOutcome::Fresh {
                value: parse_references_response(&value)?,
                encoding,
                session_id,
            }),
            LspFeatureOutcome::Stale(v) => Ok(LspFeatureOutcome::Stale(v)),
            LspFeatureOutcome::Unavailable => Ok(LspFeatureOutcome::Unavailable),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_feature_request(
        &self,
        doc_id: DocumentId,
        expected_session: Option<LspSessionId>,
        kind: LspRequestKind,
        method: &'static str,
        params_builder: ParamsBuilder,
        timeout: Option<Duration>,
        cancel: Option<CancelToken>,
    ) -> Result<LspFeatureOutcome<Value>, LspError> {
        let timeout = timeout.unwrap_or(*self.request_timeout.read().expect("lsp timeout rwlock"));
        let deadline = tokio::time::Instant::now() + timeout;
        let request_cancel = CancelOnDrop(CancelToken::new());
        let execute = async {
            let (reply_tx, reply_rx) = oneshot::channel();
            if self
                .cmd_tx
                .send(LspActorCommand::DispatchFeature {
                    doc_id,
                    expected_session,
                    kind,
                    method,
                    params_builder,
                    timeout: Some(timeout),
                    cancel: Some(request_cancel.0.clone()),
                    reply: reply_tx,
                })
                .is_err()
            {
                return Ok(LspFeatureOutcome::Unavailable);
            }

            let dispatched = match reply_rx.await {
                Ok(Ok(Some(d))) => d,
                Ok(Ok(None)) => return Ok(LspFeatureOutcome::Unavailable),
                Ok(Err(err)) => return Err(err),
                Err(_) => return Ok(LspFeatureOutcome::Unavailable),
            };

            let (stamp, raw_result) = dispatched.in_flight.wait().await;

            let (val_tx, val_rx) = oneshot::channel();
            if self
                .cmd_tx
                .send(LspActorCommand::ValidateResponse {
                    session_id: dispatched.session_id,
                    stamp,
                    result: raw_result,
                    reply: val_tx,
                })
                .is_err()
            {
                return Ok(LspFeatureOutcome::Unavailable);
            }

            match val_rx.await {
                Ok(LspValidatedResponse::Fresh(value)) => Ok(LspFeatureOutcome::Fresh {
                    value,
                    encoding: dispatched.encoding,
                    session_id: dispatched.session_id,
                }),
                Ok(LspValidatedResponse::Stale(verdict)) => Ok(LspFeatureOutcome::Stale(verdict)),
                Ok(LspValidatedResponse::Error(err)) => Err(err),
                Err(_) => Ok(LspFeatureOutcome::Unavailable),
            }
        };
        tokio::select! {
            biased;
            () = self.shutdown.0.cancelled() => Ok(LspFeatureOutcome::Unavailable),
            () = wait_for_cancel(cancel.as_ref()) => Err(LspError::Cancelled { method: method.to_string() }),
            () = tokio::time::sleep_until(deadline) => Err(LspError::Timeout {
                method: method.to_string(),
                timeout_ms: timeout.as_millis() as u64,
            }),
            result = execute => result,
        }
    }
}

async fn run_lsp_service_actor(
    mut cmd_rx: LspCommandReceiver,
    self_cmd_tx: LspCommandSender,
    event_tx: mpsc::Sender<LspServiceEvent>,
    snapshot: Arc<RwLock<LspSessionSnapshot>>,
    runtime: Handle,
    shutdown: CancelToken,
) {
    let mut tracked_open_docs: BTreeMap<u64, LspOpenDocument> = BTreeMap::new();
    let mut active: Option<ActiveSession> = None;
    let mut in_flight_startup: Option<StartupInFlight> = None;
    let mut next_generation: u64 = 1;

    let run = async {
        loop {
            if let Some(session) = active.as_mut() {
                let client = session.synchronizer.client().clone();
                if let LspLifecycleStatus::Failed { reason } = client.status() {
                    let mut snap = snapshot.write().expect("lsp snapshot rwlock");
                    if !matches!(snap.status, LspLifecycleStatus::Failed { .. }) {
                        snap.status = LspLifecycleStatus::Failed {
                            reason: reason.clone(),
                        };
                        snap.active_indexing_tokens = 0;
                        let _ = event_tx.try_send(LspServiceEvent::LifecycleChanged {
                            session_id: client.session_id(),
                            workspace_id: client.workspace_id(),
                            workspace_epoch: client.workspace_epoch(),
                            status: snap.status.clone(),
                            detail: Some(reason),
                        });
                    }
                }
                tokio::select! {
                    (status, job_cleanup_error) = client.wait_exit() => {
                        handle_server_event(LspServerEvent::Exited {
                            session_id: client.session_id(),
                            workspace_id: client.workspace_id(),
                            workspace_epoch: client.workspace_epoch(),
                            status,
                            job_cleanup_error,
                        }, session, &event_tx, &snapshot).await;
                        active = None;
                    }
                    maybe_cmd = cmd_rx.recv() => {
                        let Some(cmd) = maybe_cmd else {
                            break;
                        };
                        if handle_actor_command(
                            cmd,
                            &mut tracked_open_docs,
                            &mut active,
                            &mut in_flight_startup,
                            &mut next_generation,
                            &self_cmd_tx,
                            &event_tx,
                            &snapshot,
                            &runtime,
                        )
                        .await
                        {
                            break;
                        }
                    }
                    maybe_evt = session.event_rx.recv() => {
                        match maybe_evt {
                            Some(evt) => {
                                let cancel = session.cancel.clone();
                                let should_clear = tokio::select! {
                                    biased;
                                    result = handle_server_event(evt, session, &event_tx, &snapshot) => result,
                                    () = cancel.cancelled() => false,
                                };
                                if should_clear {
                                    active = None;
                                }
                            }
                            None => {
                                active = None;
                            }
                        }
                    }
                }
            } else {
                let Some(cmd) = cmd_rx.recv().await else {
                    break;
                };
                if handle_actor_command(
                    cmd,
                    &mut tracked_open_docs,
                    &mut active,
                    &mut in_flight_startup,
                    &mut next_generation,
                    &self_cmd_tx,
                    &event_tx,
                    &snapshot,
                    &runtime,
                )
                .await
                {
                    break;
                }
            }
        }
    };
    tokio::select! {
        biased;
        () = shutdown.cancelled() => {}
        () = run => {}
    }

    drop(cmd_rx);
    if let Some(startup) = in_flight_startup.take() {
        startup.cancel.cancel();
    }
    if let Some(mut old) = active.take() {
        old.stopping = true;
        let _ = old.synchronizer.client().shutdown().await;
    }
    *snapshot.write().expect("lsp snapshot rwlock") = LspSessionSnapshot::default();
}

#[allow(clippy::too_many_arguments)]
async fn handle_actor_command(
    cmd: LspActorCommand,
    tracked_open_docs: &mut BTreeMap<u64, LspOpenDocument>,
    active: &mut Option<ActiveSession>,
    in_flight_startup: &mut Option<StartupInFlight>,
    next_generation: &mut u64,
    self_cmd_tx: &LspCommandSender,
    event_tx: &mpsc::Sender<LspServiceEvent>,
    snapshot: &Arc<RwLock<LspSessionSnapshot>>,
    runtime: &Handle,
) -> bool {
    let cancel = match &cmd {
        LspActorCommand::OpenDocument { .. }
        | LspActorCommand::ApplyByteEdits { .. }
        | LspActorCommand::ApplyFullTextChange { .. }
        | LspActorCommand::SaveDocument { .. }
        | LspActorCommand::CloseDocument { .. }
        | LspActorCommand::UpdateDocumentIdentity { .. }
        | LspActorCommand::AcquireGraphDocument { .. }
        | LspActorCommand::ReleaseGraphDocument { .. }
        | LspActorCommand::DispatchFeature { .. } => active.as_ref().map(|s| s.cancel.clone()),
        LspActorCommand::StartupCompleted { .. } => {
            in_flight_startup.as_ref().map(|s| s.cancel.clone())
        }
        _ => None,
    };
    tokio::select! {
        biased;
        // Apply tracked document changes before interrupting a blocked wire operation.
        result = handle_actor_command_inner(
            cmd, tracked_open_docs, active, in_flight_startup, next_generation,
            self_cmd_tx, event_tx, snapshot, runtime,
        ) => result,
        () = wait_for_cancel(cancel.as_ref()) => false,
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_actor_command_inner(
    cmd: LspActorCommand,
    tracked_open_docs: &mut BTreeMap<u64, LspOpenDocument>,
    active: &mut Option<ActiveSession>,
    in_flight_startup: &mut Option<StartupInFlight>,
    next_generation: &mut u64,
    self_cmd_tx: &LspCommandSender,
    event_tx: &mpsc::Sender<LspServiceEvent>,
    snapshot: &Arc<RwLock<LspSessionSnapshot>>,
    runtime: &Handle,
) -> bool {
    match cmd {
        LspActorCommand::StartSession { req, cancel } => {
            if let Some(prev_start) = in_flight_startup.take() {
                prev_start.cancel.cancel();
            }
            if let Some(mut prev) = active.take() {
                prev.stopping = true;
                let client = prev.synchronizer.client().clone();
                runtime.spawn(async move {
                    let _ = client.shutdown().await;
                });
            }

            let generation = *next_generation;
            *next_generation = next_generation.saturating_add(1);

            let session_id = req.session_id;
            let workspace_id = req.workspace_id;
            let workspace_epoch = req.workspace_epoch;
            let target_key = req.target_key.clone();

            {
                let mut snap = snapshot.write().expect("lsp snapshot rwlock");
                *snap = LspSessionSnapshot {
                    session_id: Some(session_id),
                    workspace_id: Some(workspace_id),
                    workspace_epoch: Some(workspace_epoch),
                    status: LspLifecycleStatus::Starting,
                    position_encoding: LspPositionEncoding::Utf16,
                    features: LspServerFeatureCapabilities::default(),
                    server_name: None,
                    server_version: None,
                    target_key,
                    active_indexing_tokens: 0,
                };
            }
            let _ = event_tx.try_send(LspServiceEvent::LifecycleChanged {
                session_id,
                workspace_id,
                workspace_epoch,
                status: LspLifecycleStatus::Starting,
                detail: None,
            });

            *in_flight_startup = Some(StartupInFlight {
                generation,
                session_id,
                workspace_id,
                workspace_epoch,
                cancel: cancel.clone(),
            });

            let completion_tx = self_cmd_tx.clone();
            runtime.spawn(async move {
                let outcome = spawn_and_initialize_session(&req, cancel).await;
                let _ = completion_tx.send(LspActorCommand::StartupCompleted {
                    generation,
                    req,
                    outcome,
                });
            });
        }

        LspActorCommand::StartupCompleted {
            generation,
            req,
            outcome,
        } => {
            let is_current = in_flight_startup
                .as_ref()
                .is_some_and(|s| s.generation == generation);
            if !is_current {
                // Stale startup superseded by a newer workspace/preset switch or stop: clean up!
                if let Ok((client, _, _)) = outcome {
                    runtime.spawn(async move {
                        let _ = client.shutdown().await;
                    });
                }
                return false;
            }
            let startup = in_flight_startup.take().expect("current LSP startup");

            match outcome {
                Ok((client, event_rx, summary)) => {
                    let mut synchronizer =
                        LspDocumentSynchronizer::new(client, &summary, req.target_key.clone());
                    let mut resynced = 0usize;
                    // Folder switches retain tabs. Replay only this workspace's committed
                    // buffers, including unsaved changes. Workspace zero is loose-file mode.
                    let docs_to_open: Vec<LspOpenDocument> = tracked_open_docs
                        .values()
                        .filter(|doc| {
                            req.workspace_id == WorkspaceId(0)
                                || pinara_core::workspace::relative_path_components(
                                    &req.workspace_root,
                                    &doc.path,
                                )
                                .is_some()
                        })
                        .cloned()
                        .collect();
                    for doc in docs_to_open {
                        match synchronizer.open_document(doc).await {
                            Ok(LspDocumentSyncState::Synced { .. }) => {
                                resynced += 1;
                            }
                            Ok(_) => {}
                            Err(err) => {
                                tracing::warn!(error = %err, "failed to sync open document after LSP startup");
                                let reason = err.to_string();
                                let status = LspLifecycleStatus::Failed {
                                    reason: reason.clone(),
                                };
                                snapshot.write().expect("lsp snapshot rwlock").status =
                                    status.clone();
                                let _ = event_tx.try_send(LspServiceEvent::LifecycleChanged {
                                    session_id: req.session_id,
                                    workspace_id: req.workspace_id,
                                    workspace_epoch: req.workspace_epoch,
                                    status,
                                    detail: Some(reason),
                                });
                                return false;
                            }
                        }
                    }

                    {
                        let mut snap = snapshot.write().expect("lsp snapshot rwlock");
                        snap.session_id = Some(req.session_id);
                        snap.workspace_id = Some(req.workspace_id);
                        snap.workspace_epoch = Some(req.workspace_epoch);
                        snap.status = LspLifecycleStatus::Ready;
                        snap.position_encoding = summary.position_encoding;
                        snap.features = summary.features.clone();
                        snap.server_name = summary.server_name.clone();
                        snap.server_version = summary.server_version.clone();
                        snap.target_key = req.target_key.clone();
                        snap.active_indexing_tokens = 0;
                    }

                    let _ = event_tx.try_send(LspServiceEvent::Initialized {
                        session_id: req.session_id,
                        workspace_id: req.workspace_id,
                        workspace_epoch: req.workspace_epoch,
                        summary: summary.clone(),
                        target_key: req.target_key.clone(),
                        resynced_documents: resynced,
                    });
                    let _ = event_tx.try_send(LspServiceEvent::LifecycleChanged {
                        session_id: req.session_id,
                        workspace_id: req.workspace_id,
                        workspace_epoch: req.workspace_epoch,
                        status: LspLifecycleStatus::Ready,
                        detail: None,
                    });

                    *active = Some(ActiveSession {
                        workspace_root: req.workspace_root,
                        synchronizer,
                        graph_documents: HashMap::new(),
                        summary,
                        target_key: req.target_key,
                        event_rx,
                        active_progress_tokens: HashMap::new(),
                        stopping: false,
                        cancel: startup.cancel,
                    });
                }
                Err(err) => {
                    let reason = err.to_string();
                    {
                        let mut snap = snapshot.write().expect("lsp snapshot rwlock");
                        snap.session_id = Some(req.session_id);
                        snap.workspace_id = Some(req.workspace_id);
                        snap.workspace_epoch = Some(req.workspace_epoch);
                        snap.status = LspLifecycleStatus::Failed {
                            reason: reason.clone(),
                        };
                        snap.active_indexing_tokens = 0;
                    }
                    let _ = event_tx.try_send(LspServiceEvent::LifecycleChanged {
                        session_id: req.session_id,
                        workspace_id: req.workspace_id,
                        workspace_epoch: req.workspace_epoch,
                        status: LspLifecycleStatus::Failed {
                            reason: reason.clone(),
                        },
                        detail: Some(reason),
                    });
                }
            }
        }

        LspActorCommand::StopSession {
            clear_documents,
            reply,
        } => {
            if let Some(prev_start) = in_flight_startup.take() {
                prev_start.cancel.cancel();
                let _ = event_tx.try_send(LspServiceEvent::LifecycleChanged {
                    session_id: prev_start.session_id,
                    workspace_id: prev_start.workspace_id,
                    workspace_epoch: prev_start.workspace_epoch,
                    status: LspLifecycleStatus::SyntaxHighlightOnly,
                    detail: None,
                });
            }
            if let Some(mut prev) = active.take() {
                prev.stopping = true;
                let sid = prev.synchronizer.client().session_id();
                let wid = prev.synchronizer.client().workspace_id();
                let wep = prev.synchronizer.client().workspace_epoch();
                let _ = prev.synchronizer.client().shutdown().await;
                let _ = event_tx.try_send(LspServiceEvent::LifecycleChanged {
                    session_id: sid,
                    workspace_id: wid,
                    workspace_epoch: wep,
                    status: LspLifecycleStatus::SyntaxHighlightOnly,
                    detail: None,
                });
            }
            if clear_documents {
                tracked_open_docs.clear();
            }
            {
                let mut snap = snapshot.write().expect("lsp snapshot rwlock");
                *snap = LspSessionSnapshot::default();
            }
            if let Some(tx) = reply {
                let _ = tx.send(());
            }
        }

        LspActorCommand::OpenDocument { doc } => {
            tracked_open_docs.insert(doc.document_id.0, doc.clone());
            if let Some(session) = active.as_mut() {
                session.release_graph_path(&doc.path).await;
                let _ = session.synchronizer.open_document(doc).await;
            }
        }

        LspActorCommand::ApplyByteEdits {
            doc_id,
            new_doc_version,
            edits,
            authoritative_snapshot,
        } => {
            let authoritative_snapshot = authoritative_snapshot.map(PendingText::resolve);
            if let Some(tracked) = tracked_open_docs.get_mut(&doc_id.0) {
                tracked.document_version = new_doc_version;
                pinara_core::lsp_sync::apply_byte_edits_with_fallback(
                    &mut tracked.text,
                    &edits,
                    authoritative_snapshot.as_deref(),
                );
            }
            if let Some(session) = active.as_mut() {
                let _ = session
                    .synchronizer
                    .apply_byte_edits(
                        doc_id,
                        new_doc_version,
                        &edits,
                        authoritative_snapshot.as_deref(),
                    )
                    .await;
            }
        }

        LspActorCommand::ApplyFullTextChange {
            doc_id,
            new_doc_version,
            full_text,
        } => {
            let full_text = full_text.resolve();
            if let Some(tracked) = tracked_open_docs.get_mut(&doc_id.0) {
                tracked.document_version = new_doc_version;
                tracked.text = full_text.clone();
            }
            if let Some(session) = active.as_mut() {
                let _ = session
                    .synchronizer
                    .apply_full_text_change(doc_id, new_doc_version, full_text)
                    .await;
            }
        }

        LspActorCommand::SaveDocument {
            doc_id,
            saved_version,
            is_composing,
        } => {
            if let Some(session) = active.as_mut() {
                let _ = session
                    .synchronizer
                    .save_document(doc_id, saved_version, is_composing)
                    .await;
            }
        }

        LspActorCommand::CloseDocument { doc_id } => {
            tracked_open_docs.remove(&doc_id.0);
            if let Some(session) = active.as_mut() {
                let _ = session.synchronizer.close_document(doc_id).await;
            }
        }

        LspActorCommand::UpdateDocumentIdentity {
            doc_id,
            new_path,
            new_encoding,
            new_doc_version,
            latest_committed_text,
            language_id_override,
        } => {
            tracked_open_docs.insert(
                doc_id.0,
                LspOpenDocument {
                    document_id: doc_id,
                    path: new_path.clone(),
                    encoding: new_encoding,
                    document_version: new_doc_version,
                    text: latest_committed_text.clone(),
                    language_id_override: language_id_override.clone(),
                },
            );
            if let Some(session) = active.as_mut() {
                session.release_graph_path(&new_path).await;
                let _ = session
                    .synchronizer
                    .update_document_identity(
                        doc_id,
                        new_path,
                        new_encoding,
                        new_doc_version,
                        latest_committed_text,
                        language_id_override,
                    )
                    .await;
            }
        }

        LspActorCommand::AcquireGraphDocument {
            session_id,
            path,
            text,
            reply,
        } => {
            if !reply.is_closed()
                && let Some(session) = active
                    .as_mut()
                    .filter(|s| s.synchronizer.client().session_id() == session_id)
            {
                let result = session
                    .acquire_graph_document(path, text, self_cmd_tx)
                    .await;
                let _ = reply.send(result);
            }
        }
        LspActorCommand::ReleaseGraphDocument { session_id, doc_id } => {
            if let Some(session) = active
                .as_mut()
                .filter(|s| s.synchronizer.client().session_id() == session_id)
                && let Some(users) = session.graph_documents.get_mut(&doc_id)
            {
                *users -= 1;
                if *users == 0 {
                    session.close_graph_document(doc_id).await;
                }
            }
        }
        LspActorCommand::DispatchFeature {
            doc_id,
            expected_session,
            kind,
            method,
            params_builder,
            timeout,
            cancel,
            reply,
        } => {
            if reply.is_closed() {
                return false;
            }
            let Some(session) = active.as_mut() else {
                let _ = reply.send(Ok(None));
                return false;
            };
            let session_id = session.synchronizer.client().session_id();
            if expected_session.is_some_and(|expected| expected != session_id) {
                let _ = reply.send(Ok(None));
                return false;
            }
            let capability_ok = match kind {
                LspRequestKind::Completion => session.summary.features.completion_supported,
                LspRequestKind::Hover => session.summary.features.hover_supported,
                LspRequestKind::Definition => session.summary.features.definition_supported,
                LspRequestKind::References => session.summary.features.references_supported,
                LspRequestKind::DocumentSymbols => {
                    session.summary.features.document_symbols_supported
                }
                LspRequestKind::PrepareCallHierarchy => {
                    session.summary.features.call_hierarchy_supported
                }
                LspRequestKind::IncomingCalls => session.summary.features.incoming_calls_supported,
                LspRequestKind::OutgoingCalls => session.summary.features.outgoing_calls_supported,
                LspRequestKind::Ast => session.summary.features.ast_supported,
                LspRequestKind::Custom(_) => true,
            };
            if !capability_ok {
                let _ = reply.send(Ok(None));
                return false;
            }
            let Some(LspDocumentSyncState::Synced { uri, .. }) =
                session.synchronizer.document_state(doc_id)
            else {
                let _ = reply.send(Ok(None));
                return false;
            };

            let Some(text) = session.synchronizer.tracker().committed_text(doc_id) else {
                let _ = reply.send(Ok(None));
                return false;
            };
            if kind == LspRequestKind::Ast && text.len() as u64 > code_graph::MAX_FILE_BYTES {
                let _ = reply.send(Err(LspError::InvalidConfig {
                    message: pinara_core::tr!("code_graph.too_large").to_owned(),
                }));
                return false;
            }
            let params = params_builder(&uri, text);
            let encoding = session.synchronizer.position_encoding();
            let dispatch = session.synchronizer.dispatch_document_request(
                doc_id,
                kind,
                method,
                Some(params),
                timeout,
                cancel,
            );
            tokio::pin!(dispatch);
            let mut reply = reply;
            let res = tokio::select! {
                biased;
                () = reply.closed() => return false,
                result = &mut dispatch => result,
            }
            .map(|opt| {
                opt.map(|in_flight| DispatchedFeatureRequest {
                    session_id,
                    encoding,
                    in_flight,
                })
            });
            let _ = reply.send(res);
        }

        LspActorCommand::ValidateResponse {
            session_id,
            stamp,
            result,
            reply,
        } => {
            let validated = match active.as_mut() {
                Some(session) if session.synchronizer.client().session_id() == session_id => {
                    let response = session.synchronizer.validate_response(&stamp, result);
                    if matches!(
                        &response,
                        LspValidatedResponse::Error(LspError::RpcError {
                            code: JsonRpcError::METHOD_NOT_FOUND,
                            ..
                        })
                    ) {
                        let features = &mut session.summary.features;
                        match stamp.request_kind {
                            LspRequestKind::IncomingCalls => {
                                features.incoming_calls_supported = false
                            }
                            LspRequestKind::OutgoingCalls => {
                                features.outgoing_calls_supported = false
                            }
                            LspRequestKind::PrepareCallHierarchy => {
                                features.call_hierarchy_supported = false
                            }
                            LspRequestKind::DocumentSymbols => {
                                features.document_symbols_supported = false
                            }
                            LspRequestKind::Ast => features.ast_supported = false,
                            _ => {}
                        }
                        snapshot.write().expect("lsp snapshot rwlock").features = features.clone();
                    }
                    response
                }
                _ => LspValidatedResponse::Stale(LspFreshnessVerdict::StaleSession),
            };
            let _ = reply.send(validated);
        }

        LspActorCommand::ShutdownService => {
            return true;
        }
    }

    false
}

async fn spawn_and_initialize_session(
    req: &LspStartSessionRequest,
    cancel: CancelToken,
) -> Result<
    (
        LspClient,
        mpsc::Receiver<LspServerEvent>,
        LspInitializeSummary,
    ),
    LspError,
> {
    if cancel.is_cancelled() {
        return Err(LspError::Cancelled {
            method: "initialize".to_string(),
        });
    }
    let (client, event_rx) = LspClient::spawn(
        req.session_id,
        req.workspace_id,
        req.workspace_epoch,
        req.config.clone(),
    )?;
    let encodings = if req.preferred_encodings.is_empty() {
        vec![LspPositionEncoding::Utf16]
    } else {
        req.preferred_encodings.clone()
    };
    match client
        .initialize(
            &req.workspace_root,
            CLIENT_NAME,
            CLIENT_VERSION,
            &encodings,
            Some(cancel),
        )
        .await
    {
        Ok(summary) => Ok((client, event_rx, summary)),
        Err(err) => {
            let _ = client.terminate().await;
            Err(err)
        }
    }
}

/// Handles one server-originated event. Returns `true` when the active session has exited and
/// should be detached.
async fn handle_server_event(
    event: LspServerEvent,
    session: &mut ActiveSession,
    event_tx: &mpsc::Sender<LspServiceEvent>,
    snapshot: &Arc<RwLock<LspSessionSnapshot>>,
) -> bool {
    match event {
        LspServerEvent::ServerRequest { request, .. } => {
            let client = session.synchronizer.client();
            match request.method.as_str() {
                "window/workDoneProgress/create"
                | "client/registerCapability"
                | "client/unregisterCapability" => {
                    let _ = client.respond_to_server(request.id, Ok(Value::Null)).await;
                }
                other => {
                    let _ = client
                        .respond_to_server(
                            request.id,
                            Err(JsonRpcError::new(
                                JsonRpcError::METHOD_NOT_FOUND,
                                format!("unsupported client method: {other}"),
                            )),
                        )
                        .await;
                }
            }
            false
        }

        LspServerEvent::Notification {
            session_id,
            workspace_id,
            workspace_epoch,
            notification,
        } => {
            match notification.method.as_str() {
                "$/progress" => {
                    if let Some(params) = notification.params.as_ref()
                        && let Some((token, progress)) = parse_work_done_progress(params)
                    {
                        let latest_msg = match progress {
                            LspWorkDoneProgress::Begin {
                                title,
                                message,
                                percentage,
                            } => {
                                let formatted =
                                    format_progress_label(&title, message.as_deref(), percentage);
                                session
                                    .active_progress_tokens
                                    .insert(token, Some(formatted.clone()));
                                Some(formatted)
                            }
                            LspWorkDoneProgress::Report {
                                message,
                                percentage,
                            } => {
                                let formatted = format_progress_label(
                                    pinara_core::tr!("core.lsp.status_indexing"),
                                    message.as_deref(),
                                    percentage,
                                );
                                session
                                    .active_progress_tokens
                                    .insert(token, Some(formatted.clone()));
                                Some(formatted)
                            }
                            LspWorkDoneProgress::End { message } => {
                                session.active_progress_tokens.remove(&token);
                                message
                            }
                        };

                        let active_count = session.active_progress_tokens.len();
                        let new_status = if active_count > 0 {
                            LspLifecycleStatus::Indexing
                        } else {
                            LspLifecycleStatus::Ready
                        };

                        let status_changed = {
                            let mut snap = snapshot.write().expect("lsp snapshot rwlock");
                            snap.active_indexing_tokens = active_count;
                            if snap.status != new_status
                                && matches!(
                                    snap.status,
                                    LspLifecycleStatus::Ready | LspLifecycleStatus::Indexing
                                )
                            {
                                snap.status = new_status.clone();
                                true
                            } else {
                                false
                            }
                        };

                        let _ = event_tx.try_send(LspServiceEvent::IndexingProgress {
                            session_id,
                            workspace_id,
                            workspace_epoch,
                            active_tokens: active_count,
                            message: latest_msg.clone(),
                        });
                        if status_changed {
                            let _ = event_tx.try_send(LspServiceEvent::LifecycleChanged {
                                session_id,
                                workspace_id,
                                workspace_epoch,
                                status: new_status,
                                detail: latest_msg,
                            });
                        }
                    }
                }
                "textDocument/publishDiagnostics" => {
                    if let Some(params_val) = notification.params.as_ref() {
                        match parse_publish_diagnostics_params(params_val) {
                            Ok(parsed) => {
                                let verdict =
                                    session.synchronizer.check_publish_diagnostics_freshness(
                                        session_id,
                                        workspace_id,
                                        workspace_epoch,
                                        session.target_key.as_deref(),
                                        &parsed.uri,
                                        parsed.version,
                                    );
                                let graph_only = session
                                    .synchronizer
                                    .tracker()
                                    .document_id_for_uri(&parsed.uri)
                                    .is_some_and(|id| session.graph_documents.contains_key(&id));
                                if verdict.is_fresh() && !graph_only {
                                    let _ =
                                        event_tx.try_send(LspServiceEvent::DiagnosticsPublished {
                                            session_id,
                                            workspace_id,
                                            workspace_epoch,
                                            target_key: session.target_key.clone(),
                                            params: parsed,
                                            encoding: session.synchronizer.position_encoding(),
                                        });
                                } else {
                                    tracing::debug!(
                                        uri = %parsed.uri,
                                        verdict = ?verdict,
                                        "dropped stale publishDiagnostics"
                                    );
                                }
                            }
                            Err(err) => {
                                tracing::warn!(error = %err, "ignored malformed publishDiagnostics");
                            }
                        }
                    }
                }
                _ => {}
            }
            false
        }

        LspServerEvent::StderrChunk {
            session_id,
            workspace_id,
            workspace_epoch,
            text,
        } => {
            let has_gaps = session.synchronizer.client().stderr_has_gaps();
            let _ = event_tx.try_send(LspServiceEvent::StderrChunk {
                session_id,
                workspace_id,
                workspace_epoch,
                text,
                has_gaps,
            });
            false
        }

        LspServerEvent::ProtocolError {
            session_id,
            workspace_id,
            workspace_epoch,
            error,
        } => {
            if !session.stopping {
                let reason = error.to_string();
                {
                    let mut snap = snapshot.write().expect("lsp snapshot rwlock");
                    snap.status = LspLifecycleStatus::Failed {
                        reason: reason.clone(),
                    };
                    snap.active_indexing_tokens = 0;
                }
                let _ = event_tx.try_send(LspServiceEvent::LifecycleChanged {
                    session_id,
                    workspace_id,
                    workspace_epoch,
                    status: LspLifecycleStatus::Failed {
                        reason: reason.clone(),
                    },
                    detail: Some(reason),
                });
            }
            false
        }

        LspServerEvent::Exited {
            session_id,
            workspace_id,
            workspace_epoch,
            status,
            job_cleanup_error,
        } => {
            if !session.stopping {
                let mut detail = pinara_core::tr!(
                    "engine.lsp.server_unexpected_exit",
                    status = format!("{status:?}")
                );
                if let Some(cleanup_err) = job_cleanup_error {
                    detail.push_str(&pinara_core::tr!(
                        "engine.lsp.cleanup_warning_suffix",
                        err = cleanup_err
                    ));
                }
                {
                    let mut snap = snapshot.write().expect("lsp snapshot rwlock");
                    snap.status = LspLifecycleStatus::Failed {
                        reason: detail.clone(),
                    };
                    snap.active_indexing_tokens = 0;
                }
                let _ = event_tx.try_send(LspServiceEvent::LifecycleChanged {
                    session_id,
                    workspace_id,
                    workspace_epoch,
                    status: LspLifecycleStatus::Failed {
                        reason: detail.clone(),
                    },
                    detail: Some(detail.clone()),
                });
                let _ = event_tx.try_send(LspServiceEvent::ServerCrashed {
                    session_id,
                    workspace_id,
                    workspace_epoch,
                    status,
                    detail,
                });
            }
            true
        }

        LspServerEvent::LifecycleChanged { .. } => false,
    }
}

fn format_progress_label(title: &str, message: Option<&str>, percentage: Option<u32>) -> String {
    let mut out = title.to_string();
    if let Some(msg) = message.filter(|m| !m.trim().is_empty()) {
        if !out.is_empty() {
            out.push_str(": ");
        }
        out.push_str(msg.trim());
    }
    if let Some(pct) = percentage {
        out.push_str(&format!(" ({pct}%)"));
    }
    out
}
