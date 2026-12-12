use std::path::PathBuf;
use std::time::Duration;

use pinara_core::{
    DocumentId, DocumentLspBinding, LspDocumentStamp, LspDocumentSyncState, LspDocumentSyncTracker,
    LspError, LspFreshnessVerdict, LspInitializeSummary, LspLifecycleStatus, LspOpenDocument,
    LspPositionEncoding, LspRequestKind, LspSessionId, LspSyncCoalescingPolicy,
    LspSyncNotification, LspTargetStamp, TextByteEdit, TextEncoding, WorkspaceEpoch, WorkspaceId,
};
use serde_json::Value;

use crate::lsp::client::{LspClient, LspPendingRequest, wait_for_cancel};
use crate::process::CancelToken;

/// Validated result of a stamped document-scoped LSP request after checking workspace, session,
/// target, document version, LSP version, and request sequence freshness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LspValidatedResponse {
    Fresh(Value),
    Stale(LspFreshnessVerdict),
    Error(LspError),
}

/// An in-flight document-scoped LSP request that has already been enqueued on `LspClient`'s FIFO
/// stdin channel strictly after any preceding `didChange` notification.
pub struct LspInFlightDocumentRequest {
    stamp: LspDocumentStamp,
    pending: LspPendingRequest,
}

impl LspInFlightDocumentRequest {
    pub fn stamp(&self) -> &LspDocumentStamp {
        &self.stamp
    }

    /// Awaits the raw JSON-RPC response and returns `(stamp, result)` so the caller can validate
    /// freshness against the live `LspDocumentSynchronizer`.
    pub async fn wait(self) -> (LspDocumentStamp, Result<Value, LspError>) {
        let result = self.pending.wait().await;
        (self.stamp, result)
    }
}

/// Async document synchronization orchestrator bridging `LspDocumentSyncTracker` and `LspClient`.
///
/// Guarantees:
/// - Strict FIFO ordering of `didOpen` / `didChange` / `didSave` / `didClose` and requests;
/// - Version-consecutive edit coalescing with controlled full-text fallback (never drops edits);
/// - Non-UTF-8 compatibility gating (GBK/UTF-16 skipped until converted to UTF-8);
/// - IME preedit safety (uncommitted composition text is never sent as saved);
/// - Crash/restart document resynchronization preserving all unsaved open buffers;
/// - Workspace / session / target / document-version / out-of-order response staleness filtering.
pub struct LspDocumentSynchronizer {
    client: LspClient,
    tracker: LspDocumentSyncTracker,
}

impl LspDocumentSynchronizer {
    pub fn new(
        client: LspClient,
        init_summary: &LspInitializeSummary,
        target_key: Option<String>,
    ) -> Self {
        let target_stamp = LspTargetStamp {
            workspace_id: client.workspace_id(),
            workspace_epoch: client.workspace_epoch(),
            session_id: client.session_id(),
            target_key,
        };
        let tracker = LspDocumentSyncTracker::new(
            target_stamp,
            init_summary.position_encoding,
            init_summary.text_document_sync,
        );
        Self { client, tracker }
    }

    pub fn with_coalescing_policy(mut self, policy: LspSyncCoalescingPolicy) -> Self {
        self.tracker = self.tracker.with_coalescing_policy(policy);
        self
    }

    pub fn client(&self) -> &LspClient {
        &self.client
    }

    pub fn tracker(&self) -> &LspDocumentSyncTracker {
        &self.tracker
    }

    pub fn position_encoding(&self) -> LspPositionEncoding {
        self.tracker.position_encoding()
    }

    pub fn document_state(&self, doc_id: DocumentId) -> Option<LspDocumentSyncState> {
        self.tracker.document_state(doc_id)
    }

    pub fn document_binding(&self, doc_id: DocumentId) -> Option<DocumentLspBinding> {
        self.tracker.document_binding(doc_id)
    }

    /// Opens a document and immediately emits `textDocument/didOpen` (when UTF-8 & supported).
    pub async fn open_document(
        &mut self,
        doc: LspOpenDocument,
    ) -> Result<LspDocumentSyncState, LspError> {
        let (state, notifications) = self.tracker.open_document(doc);
        self.send_notifications(notifications).await?;
        Ok(state)
    }

    /// Queues committed byte edits without sending immediately so rapid edits can coalesce into a
    /// single version-consecutive `didChange` on flush.
    pub fn queue_byte_edits(
        &mut self,
        doc_id: DocumentId,
        new_doc_version: u64,
        edits: &[TextByteEdit],
        authoritative_snapshot: Option<&str>,
    ) -> bool {
        self.tracker
            .queue_byte_edits(doc_id, new_doc_version, edits, authoritative_snapshot)
    }

    /// Flushes queued edits for `doc_id` onto the FIFO `stdin` channel.
    pub async fn flush_pending_edits(&mut self, doc_id: DocumentId) -> Result<bool, LspError> {
        let Some(notif) = self.tracker.flush_pending_edits(doc_id) else {
            return Ok(false);
        };
        self.send_notification(notif).await?;
        Ok(true)
    }

    /// Flushes queued edits for all tracked documents in deterministic order.
    pub async fn flush_all_pending_edits(&mut self) -> Result<usize, LspError> {
        let notifications = self.tracker.flush_all_pending_edits();
        let count = notifications.len();
        self.send_notifications(notifications).await?;
        Ok(count)
    }

    /// Queues and immediately emits a version-consecutive `textDocument/didChange`.
    pub async fn apply_byte_edits(
        &mut self,
        doc_id: DocumentId,
        new_doc_version: u64,
        edits: &[TextByteEdit],
        authoritative_snapshot: Option<&str>,
    ) -> Result<bool, LspError> {
        let Some(notif) =
            self.tracker
                .apply_byte_edits(doc_id, new_doc_version, edits, authoritative_snapshot)
        else {
            return Ok(false);
        };
        self.send_notification(notif).await?;
        Ok(true)
    }

    /// Emits a controlled full-text `textDocument/didChange` (e.g. external reload or recovery).
    pub async fn apply_full_text_change(
        &mut self,
        doc_id: DocumentId,
        new_doc_version: u64,
        full_text: String,
    ) -> Result<bool, LspError> {
        let Some(notif) = self
            .tracker
            .apply_full_text_change(doc_id, new_doc_version, full_text)
        else {
            return Ok(false);
        };
        self.send_notification(notif).await?;
        Ok(true)
    }

    /// Flushes pending committed edits and emits `textDocument/didSave` unless IME composition is active.
    pub async fn save_document(
        &mut self,
        doc_id: DocumentId,
        saved_version: u64,
        is_composing: bool,
    ) -> Result<bool, LspError> {
        let notifications = self
            .tracker
            .save_document(doc_id, saved_version, is_composing);
        let sent_save = notifications
            .iter()
            .any(|n| matches!(n, LspSyncNotification::DidSave { .. }));
        self.send_notifications(notifications).await?;
        Ok(sent_save)
    }

    /// Closes `doc_id` and emits `textDocument/didClose` if synchronized.
    pub async fn close_document(&mut self, doc_id: DocumentId) -> Result<bool, LspError> {
        let notifications = self.tracker.close_document(doc_id);
        let sent = !notifications.is_empty();
        self.send_notifications(notifications).await?;
        Ok(sent)
    }

    /// Handles Save As or encoding conversion (`didClose` old URI + `didOpen` new URI).
    pub async fn update_document_identity(
        &mut self,
        doc_id: DocumentId,
        new_path: PathBuf,
        new_encoding: TextEncoding,
        new_doc_version: u64,
        latest_committed_text: String,
        language_id_override: Option<String>,
    ) -> Result<LspDocumentSyncState, LspError> {
        let (state, notifications) = self.tracker.update_document_identity(
            doc_id,
            new_path,
            new_encoding,
            new_doc_version,
            latest_committed_text,
            language_id_override,
        );
        self.send_notifications(notifications).await?;
        Ok(state)
    }

    /// Attaches a newly spawned & initialized `LspClient` after a server crash or target switch,
    /// immediately re-emitting `didOpen` (version 1) for all open eligible documents with their
    /// latest unsaved in-memory committed text.
    pub async fn reattach_restarted_client(
        &mut self,
        new_client: LspClient,
        init_summary: &LspInitializeSummary,
        target_key: Option<String>,
    ) -> Result<usize, LspError> {
        let new_target = LspTargetStamp {
            workspace_id: new_client.workspace_id(),
            workspace_epoch: new_client.workspace_epoch(),
            session_id: new_client.session_id(),
            target_key,
        };
        let notifications = self.tracker.reset_for_restarted_session(
            new_target,
            init_summary.position_encoding,
            init_summary.text_document_sync,
        );
        let resynced = notifications.len();
        self.client = new_client;
        self.send_notifications(notifications).await?;
        Ok(resynced)
    }

    /// Flushes any pending edits for `doc_id`, stamps the request with workspace/session/target/
    /// document-version/request-seq, enqueues it on the FIFO `stdin` channel, and returns a
    /// handle that can be awaited concurrently alongside further edits or requests.
    pub async fn dispatch_document_request(
        &mut self,
        doc_id: DocumentId,
        kind: LspRequestKind,
        method: impl Into<String>,
        params: Option<Value>,
        timeout: Option<Duration>,
        cancel: Option<CancelToken>,
    ) -> Result<Option<LspInFlightDocumentRequest>, LspError> {
        let method = method.into();
        let timeout = timeout.unwrap_or(self.client.request_timeout());
        let deadline = tokio::time::Instant::now() + timeout;
        let dispatch = async {
            let Some((stamp, flush_notif)) = self.tracker.begin_request(doc_id, kind) else {
                return Ok(None);
            };
            if let Some(notif) = flush_notif {
                self.send_notification(notif).await?;
            }
            let pending = self
                .client
                .start_request(
                    method.clone(),
                    params,
                    Some(deadline.saturating_duration_since(tokio::time::Instant::now())),
                    cancel.clone(),
                )
                .await?;
            Ok(Some(LspInFlightDocumentRequest { stamp, pending }))
        };
        tokio::select! {
            biased;
            () = wait_for_cancel(cancel.as_ref()) => Err(LspError::Cancelled { method: method.clone() }),
            () = tokio::time::sleep_until(deadline) => Err(LspError::Timeout {
                method: method.clone(),
                timeout_ms: timeout.as_millis() as u64,
            }),
            result = dispatch => result,
        }
    }

    /// Validates an arrived response against current workspace, session, target, document version,
    /// LSP version, and request sequence so stale or out-of-order responses are cleanly dropped.
    pub fn validate_response(
        &self,
        stamp: &LspDocumentStamp,
        result: Result<Value, LspError>,
    ) -> LspValidatedResponse {
        if matches!(
            self.client.status(),
            LspLifecycleStatus::Failed { .. }
                | LspLifecycleStatus::ShuttingDown
                | LspLifecycleStatus::Stopped
        ) {
            return LspValidatedResponse::Stale(LspFreshnessVerdict::StaleSession);
        }
        let verdict = self.tracker.check_response_freshness(stamp);
        if !verdict.is_fresh() {
            return LspValidatedResponse::Stale(verdict);
        }
        match result {
            Ok(val) => LspValidatedResponse::Fresh(val),
            Err(err) => LspValidatedResponse::Error(err),
        }
    }

    /// Validates an incoming `textDocument/publishDiagnostics` notification against current
    /// workspace, session, target, and open document version.
    pub fn check_publish_diagnostics_freshness(
        &self,
        session_id: LspSessionId,
        workspace_id: WorkspaceId,
        workspace_epoch: WorkspaceEpoch,
        target_key: Option<&str>,
        uri: &str,
        diagnostic_version: Option<i32>,
    ) -> LspFreshnessVerdict {
        if matches!(
            self.client.status(),
            LspLifecycleStatus::Failed { .. }
                | LspLifecycleStatus::ShuttingDown
                | LspLifecycleStatus::Stopped
        ) {
            return LspFreshnessVerdict::StaleSession;
        }
        self.tracker.check_publish_diagnostics_freshness(
            session_id,
            workspace_id,
            workspace_epoch,
            target_key,
            uri,
            diagnostic_version,
        )
    }

    async fn send_notifications(
        &self,
        notifications: Vec<LspSyncNotification>,
    ) -> Result<(), LspError> {
        for notif in notifications {
            self.send_notification(notif).await?;
        }
        Ok(())
    }

    async fn send_notification(&self, notif: LspSyncNotification) -> Result<(), LspError> {
        self.client
            .send_notification(notif.method(), Some(notif.params()))
            .await
    }
}
