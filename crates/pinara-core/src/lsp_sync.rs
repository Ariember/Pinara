use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::document::{DocumentId, DocumentLspBinding, TextEncoding};
use crate::lsp::{
    JsonRpcNotification, LspPositionEncoding, LspSessionId, LspTextDocumentSyncCapabilities,
    LspTextDocumentSyncKind, path_to_file_uri,
};
use crate::lsp_position::{LineIndex, LspRange, TextByteEdit};
use crate::task::{WorkspaceEpoch, WorkspaceId};
use crate::workspace::{FilePathKey, strip_windows_verbatim_prefix};

/// Default upper bound on incremental `contentChanges` entries coalesced into a single `didChange`
/// before falling back to a controlled full-text sync.
pub const DEFAULT_MAX_INCREMENTAL_EDITS_PER_CHANGE: usize = 64;

/// Detects the LSP `languageId` for C/C++ source and header files supported by `clangd`.
///
/// Returns `None` for non-C/C++ files (e.g. `.md`, `.toml`, `.ld`, `CMakeLists.txt`) so
/// `clangd` is not spammed with unsupported documents.
pub fn lsp_language_id_for_path(path: &Path) -> Option<&'static str> {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("c" | "h") => Some("c"),
        Some("cc" | "cpp" | "cxx" | "hpp" | "hxx" | "hh" | "inl") => Some("cpp"),
        _ => None,
    }
}

/// A single LSP 3.17 `TextDocumentContentChangeEvent` (either incremental range or full text).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LspTextDocumentContentChangeEvent {
    Incremental { range: LspRange, text: String },
    Full { text: String },
}

impl LspTextDocumentContentChangeEvent {
    pub fn to_json(&self) -> Value {
        match self {
            Self::Incremental { range, text } => json!({
                "range": {
                    "start": { "line": range.start.line, "character": range.start.character },
                    "end": { "line": range.end.line, "character": range.end.character },
                },
                "text": text,
            }),
            Self::Full { text } => json!({
                "text": text,
            }),
        }
    }
}

/// Applies an LSP 3.17 `TextDocumentContentChangeEvent` to an in-memory UTF-8 document buffer
/// using the negotiated `LspPositionEncoding`.
///
/// Used to verify exact server-side replay equivalence in unit/integration tests.
pub fn apply_lsp_content_change(
    text: &mut String,
    change: &LspTextDocumentContentChangeEvent,
    encoding: LspPositionEncoding,
) {
    match change {
        LspTextDocumentContentChangeEvent::Full { text: new_text } => {
            text.clear();
            text.push_str(new_text);
        }
        LspTextDocumentContentChangeEvent::Incremental { range, text: rep } => {
            let index = LineIndex::new(text);
            let byte_range = index.lsp_range_to_byte_range(text, *range, encoding);
            text.replace_range(byte_range, rep);
        }
    }
}

/// Typed LSP document synchronization notification ready to be serialized onto FIFO `stdin`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LspSyncNotification {
    DidOpen {
        uri: String,
        language_id: String,
        version: i32,
        text: String,
    },
    DidChange {
        uri: String,
        version: i32,
        content_changes: Vec<LspTextDocumentContentChangeEvent>,
    },
    DidSave {
        uri: String,
        text: Option<String>,
    },
    DidClose {
        uri: String,
    },
}

impl LspSyncNotification {
    pub fn method(&self) -> &'static str {
        match self {
            Self::DidOpen { .. } => "textDocument/didOpen",
            Self::DidChange { .. } => "textDocument/didChange",
            Self::DidSave { .. } => "textDocument/didSave",
            Self::DidClose { .. } => "textDocument/didClose",
        }
    }

    pub fn params(&self) -> Value {
        match self {
            Self::DidOpen {
                uri,
                language_id,
                version,
                text,
            } => build_did_open_params(uri, language_id, *version, text),
            Self::DidChange {
                uri,
                version,
                content_changes,
            } => build_did_change_params(uri, *version, content_changes),
            Self::DidSave { uri, text } => build_did_save_params(uri, text.as_deref()),
            Self::DidClose { uri } => build_did_close_params(uri),
        }
    }

    pub fn to_json_rpc_notification(&self) -> JsonRpcNotification {
        JsonRpcNotification {
            method: self.method().to_string(),
            params: Some(self.params()),
        }
    }
}

pub fn build_did_open_params(uri: &str, language_id: &str, version: i32, text: &str) -> Value {
    json!({
        "textDocument": {
            "uri": uri,
            "languageId": language_id,
            "version": version,
            "text": text,
        }
    })
}

pub fn build_did_change_params(
    uri: &str,
    version: i32,
    content_changes: &[LspTextDocumentContentChangeEvent],
) -> Value {
    let changes: Vec<Value> = content_changes.iter().map(|c| c.to_json()).collect();
    json!({
        "textDocument": {
            "uri": uri,
            "version": version,
        },
        "contentChanges": changes,
    })
}

pub fn build_did_save_params(uri: &str, text: Option<&str>) -> Value {
    match text {
        Some(full_text) => json!({
            "textDocument": { "uri": uri },
            "text": full_text,
        }),
        None => json!({
            "textDocument": { "uri": uri },
        }),
    }
}

pub fn build_did_close_params(uri: &str) -> Value {
    json!({
        "textDocument": { "uri": uri },
    })
}

/// Coalescing thresholds controlling when batched edits stay incremental versus switching to a
/// controlled full-text `didChange` notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspSyncCoalescingPolicy {
    pub max_incremental_edits_per_change: usize,
}

impl Default for LspSyncCoalescingPolicy {
    fn default() -> Self {
        Self {
            max_incremental_edits_per_change: DEFAULT_MAX_INCREMENTAL_EDITS_PER_CHANGE,
        }
    }
}

/// Descriptor for opening a document in `LspDocumentSyncTracker`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspOpenDocument {
    pub document_id: DocumentId,
    pub path: PathBuf,
    pub encoding: TextEncoding,
    pub document_version: u64,
    /// LF-normalized committed editor text (must exclude uncommitted IME preedit text).
    pub text: String,
    /// Optional explicit LSP `languageId`; defaults to `lsp_language_id_for_path(&path)`.
    pub language_id_override: Option<String>,
}

/// Current synchronization status for an open document tracked by `LspDocumentSyncTracker`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LspDocumentSyncState {
    Synced {
        uri: String,
        language_id: String,
        lsp_version: i32,
        document_version: u64,
    },
    SkippedNonUtf8 {
        encoding: TextEncoding,
        note: &'static str,
    },
    SkippedUnsupportedLanguage,
}

/// Identity stamp pinning LSP state to one workspace, epoch, server session, and active target/build dir.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LspTargetStamp {
    pub workspace_id: WorkspaceId,
    pub workspace_epoch: WorkspaceEpoch,
    pub session_id: LspSessionId,
    /// Fingerprint of the active CMake preset / target / compile_commands directory.
    pub target_key: Option<String>,
}

/// Logical category of an async LSP request so out-of-order responses of the same kind supersede
/// older requests without interfering with orthogonal request kinds.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LspRequestKind {
    Completion,
    Hover,
    Definition,
    References,
    DocumentSymbols,
    PrepareCallHierarchy,
    IncomingCalls,
    OutgoingCalls,
    Ast,
    Custom(String),
}

/// Immutable context stamp attached to an outgoing document-scoped LSP request.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LspDocumentStamp {
    pub target: LspTargetStamp,
    pub document_id: DocumentId,
    pub uri: String,
    pub document_version: u64,
    pub lsp_version: i32,
    pub request_kind: LspRequestKind,
    pub request_seq: u64,
}

/// Result of verifying whether an asynchronous LSP response or `publishDiagnostics` notification
/// is still fresh for the current workspace, target, session, document version, and request order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LspFreshnessVerdict {
    Fresh,
    StaleWorkspace,
    StaleSession,
    StaleTarget,
    DocumentNotTracked,
    DocumentNotSynced,
    StaleUri,
    StaleDocumentVersion { expected: u64, got: u64 },
    StaleLspVersion { expected: i32, got: i32 },
    SupersededRequest { latest_seq: u64, got_seq: u64 },
}

impl LspFreshnessVerdict {
    pub fn is_fresh(&self) -> bool {
        matches!(self, Self::Fresh)
    }
}

#[derive(Debug, Clone)]
enum SyncMode {
    Synced {
        uri: String,
        language_id: String,
        lsp_version: i32,
        synced_text: String,
        /// Built on the first incremental edit and kept in sync with committed_text.
        line_index: Option<LineIndex>,
        pending_changes: Vec<LspTextDocumentContentChangeEvent>,
        pending_force_full: bool,
        pending_dirty: bool,
        latest_request_seq: HashMap<LspRequestKind, u64>,
    },
    SkippedNonUtf8 {
        note: &'static str,
    },
    SkippedUnsupportedLanguage,
}

#[derive(Debug, Clone)]
struct TrackedDocument {
    document_id: DocumentId,
    path: PathBuf,
    path_key: FilePathKey,
    encoding: TextEncoding,
    language_id_override: Option<String>,
    document_version: u64,
    /// Latest committed LF-normalized text (including queued edits not yet flushed on the wire).
    committed_text: String,
    mode: SyncMode,
}

impl TrackedDocument {
    fn sync_state(&self) -> LspDocumentSyncState {
        match &self.mode {
            SyncMode::Synced {
                uri,
                language_id,
                lsp_version,
                ..
            } => LspDocumentSyncState::Synced {
                uri: uri.clone(),
                language_id: language_id.clone(),
                lsp_version: *lsp_version,
                document_version: self.document_version,
            },
            SyncMode::SkippedNonUtf8 { note } => LspDocumentSyncState::SkippedNonUtf8 {
                encoding: self.encoding,
                note,
            },
            SyncMode::SkippedUnsupportedLanguage => {
                LspDocumentSyncState::SkippedUnsupportedLanguage
            }
        }
    }

    fn binding(&self) -> DocumentLspBinding {
        let synced_version = match &self.mode {
            SyncMode::Synced { pending_dirty, .. } => {
                if *pending_dirty {
                    None
                } else {
                    Some(self.document_version)
                }
            }
            SyncMode::SkippedNonUtf8 { .. } | SyncMode::SkippedUnsupportedLanguage => None,
        };
        DocumentLspBinding {
            synced_version,
            utf8_compatible: self.encoding.is_utf8(),
        }
    }

    fn active_uri(&self) -> Option<&str> {
        match &self.mode {
            SyncMode::Synced { uri, .. } => Some(uri.as_str()),
            _ => None,
        }
    }
}

/// Deterministic, I/O-free state machine coordinating LSP document lifecycle (`didOpen`,
/// `didChange`, `didSave`, `didClose`), version-consecutive edit coalescing, controlled full-sync
/// fallback, crash/restart document resynchronization, and stale/out-of-order response filtering.
#[derive(Debug, Clone)]
pub struct LspDocumentSyncTracker {
    target_stamp: LspTargetStamp,
    position_encoding: LspPositionEncoding,
    sync_capabilities: LspTextDocumentSyncCapabilities,
    coalescing_policy: LspSyncCoalescingPolicy,
    documents: HashMap<DocumentId, TrackedDocument>,
    uri_to_doc: HashMap<String, DocumentId>,
    path_key_to_doc: HashMap<FilePathKey, DocumentId>,
    next_request_seq: u64,
}

impl LspDocumentSyncTracker {
    pub fn new(
        target_stamp: LspTargetStamp,
        position_encoding: LspPositionEncoding,
        sync_capabilities: LspTextDocumentSyncCapabilities,
    ) -> Self {
        Self {
            target_stamp,
            position_encoding,
            sync_capabilities,
            coalescing_policy: LspSyncCoalescingPolicy::default(),
            documents: HashMap::new(),
            uri_to_doc: HashMap::new(),
            path_key_to_doc: HashMap::new(),
            next_request_seq: 0,
        }
    }

    pub fn with_coalescing_policy(mut self, policy: LspSyncCoalescingPolicy) -> Self {
        self.coalescing_policy = LspSyncCoalescingPolicy {
            max_incremental_edits_per_change: policy.max_incremental_edits_per_change.max(1),
        };
        self
    }

    pub fn target_stamp(&self) -> &LspTargetStamp {
        &self.target_stamp
    }

    pub fn position_encoding(&self) -> LspPositionEncoding {
        self.position_encoding
    }

    pub fn sync_capabilities(&self) -> LspTextDocumentSyncCapabilities {
        self.sync_capabilities
    }

    pub fn tracked_document_count(&self) -> usize {
        self.documents.len()
    }

    pub fn document_state(&self, doc_id: DocumentId) -> Option<LspDocumentSyncState> {
        self.documents.get(&doc_id).map(TrackedDocument::sync_state)
    }

    pub fn document_binding(&self, doc_id: DocumentId) -> Option<DocumentLspBinding> {
        self.documents.get(&doc_id).map(TrackedDocument::binding)
    }

    pub fn document_id_for_uri(&self, uri: &str) -> Option<DocumentId> {
        self.uri_to_doc.get(uri).copied()
    }

    pub fn document_id_for_path(&self, path: &Path) -> Option<DocumentId> {
        let key = FilePathKey::from_path(&strip_windows_verbatim_prefix(path));
        self.path_key_to_doc.get(&key).copied()
    }

    /// Returns the latest committed in-memory text tracked for `doc_id`.
    pub fn committed_text(&self, doc_id: DocumentId) -> Option<&str> {
        self.documents
            .get(&doc_id)
            .map(|d| d.committed_text.as_str())
    }

    /// Returns the last text actually emitted on the wire to the server for `doc_id`.
    pub fn synced_text(&self, doc_id: DocumentId) -> Option<&str> {
        match self.documents.get(&doc_id).map(|d| &d.mode) {
            Some(SyncMode::Synced { synced_text, .. }) => Some(synced_text.as_str()),
            _ => None,
        }
    }

    /// Returns the current wire `lsp_version` for a synced document.
    pub fn lsp_version(&self, doc_id: DocumentId) -> Option<i32> {
        match self.documents.get(&doc_id).map(|d| &d.mode) {
            Some(SyncMode::Synced { lsp_version, .. }) => Some(*lsp_version),
            _ => None,
        }
    }

    /// Registers an open document and returns its sync state plus ordered wire notifications.
    ///
    /// Non-UTF-8 documents (e.g. GBK / UTF-16) and unsupported file types are tracked locally
    /// without emitting `didOpen`, preserving their committed buffer in case the user later
    /// converts encoding to UTF-8 or saves as a C/C++ source file.
    pub fn open_document(
        &mut self,
        doc: LspOpenDocument,
    ) -> (LspDocumentSyncState, Vec<LspSyncNotification>) {
        let mut notifications = Vec::new();
        if self.documents.contains_key(&doc.document_id) {
            notifications.extend(self.close_document(doc.document_id));
        }

        let clean_path = strip_windows_verbatim_prefix(&doc.path);
        let path_key = FilePathKey::from_path(&clean_path);
        let (mode, open_notif) = self.build_initial_mode(
            &clean_path,
            doc.encoding,
            doc.language_id_override.as_deref(),
            &doc.text,
        );
        if let Some(notif) = open_notif {
            notifications.push(notif);
        }

        let tracked = TrackedDocument {
            document_id: doc.document_id,
            path: clean_path,
            path_key: path_key.clone(),
            encoding: doc.encoding,
            language_id_override: doc.language_id_override,
            document_version: doc.document_version,
            committed_text: doc.text,
            mode,
        };
        let state = tracked.sync_state();
        if let Some(uri) = tracked.active_uri() {
            self.uri_to_doc.insert(uri.to_string(), doc.document_id);
        }
        self.path_key_to_doc.insert(path_key, doc.document_id);
        self.documents.insert(doc.document_id, tracked);

        (state, notifications)
    }

    /// Queues one or more byte-based committed edits for `doc_id` without dropping any edit.
    ///
    /// Call `flush_pending_edits` to emit a single version-consecutive `didChange` notification
    /// (carrying sequential incremental `contentChanges`, or a controlled full-text fallback if
    /// the server requires Full sync, the batch exceeds `max_incremental_edits_per_change`, or
    /// any byte span fails boundary/snapshot verification).
    pub fn queue_byte_edits(
        &mut self,
        doc_id: DocumentId,
        new_doc_version: u64,
        edits: &[TextByteEdit],
        authoritative_snapshot: Option<&str>,
    ) -> bool {
        let encoding = self.position_encoding;
        let sync_kind = self.sync_capabilities.change;
        let max_inc = self.coalescing_policy.max_incremental_edits_per_change;

        let Some(doc) = self.documents.get_mut(&doc_id) else {
            return false;
        };

        doc.document_version = new_doc_version;

        // Apply edits to committed_text for non-synced documents too so crash-restart / encoding
        // conversion always sees the latest unsaved text.
        if !matches!(doc.mode, SyncMode::Synced { .. }) {
            apply_byte_edits_with_fallback(&mut doc.committed_text, edits, authoritative_snapshot);
            return true;
        }

        let SyncMode::Synced {
            line_index,
            pending_changes,
            pending_force_full,
            pending_dirty,
            ..
        } = &mut doc.mode
        else {
            unreachable!();
        };

        if edits.is_empty() {
            if let Some(snap) = authoritative_snapshot
                && snap != doc.committed_text
            {
                doc.committed_text.clear();
                doc.committed_text.push_str(snap);
                *line_index = None;
                pending_changes.clear();
                *pending_force_full = true;
                *pending_dirty = true;
            }
            return true;
        }

        let can_incremental = sync_kind == LspTextDocumentSyncKind::Incremental
            && !*pending_force_full
            && pending_changes.len().saturating_add(edits.len()) <= max_inc;

        let mut remaining = edits;
        if can_incremental {
            let text = &mut doc.committed_text;
            let index = line_index.get_or_insert_with(|| LineIndex::new(text));
            while let Some((edit, rest)) = remaining.split_first() {
                let span = edit.start_byte..edit.old_end_byte;
                if text.get(span.clone()).is_none() {
                    break;
                }
                let range = index.byte_range_to_lsp_range(text, span.clone(), encoding);
                text.replace_range(span, &edit.new_text);
                index.apply_edit(edit);
                pending_changes.push(LspTextDocumentContentChangeEvent::Incremental {
                    range,
                    text: edit.new_text.clone(),
                });
                remaining = rest;
            }

            if remaining.is_empty()
                && authoritative_snapshot.is_none_or(|expected| text == expected)
            {
                *pending_dirty = true;
                return true;
            }
        }

        // A valid prefix is already committed. Without a snapshot, replay only the rest.
        apply_byte_edits_with_fallback(&mut doc.committed_text, remaining, authoritative_snapshot);
        *line_index = None;
        pending_changes.clear();
        *pending_force_full = true;
        *pending_dirty = true;
        true
    }

    /// Flushes any queued edits for `doc_id` into a single version-consecutive `didChange`
    /// notification. Returns `None` if nothing changed or server sync kind is `None`.
    pub fn flush_pending_edits(&mut self, doc_id: DocumentId) -> Option<LspSyncNotification> {
        let sync_kind = self.sync_capabilities.change;
        let doc = self.documents.get_mut(&doc_id)?;
        let SyncMode::Synced {
            uri,
            lsp_version,
            synced_text,
            pending_changes,
            pending_force_full,
            pending_dirty,
            ..
        } = &mut doc.mode
        else {
            return None;
        };

        if !*pending_dirty {
            return None;
        }
        *pending_dirty = false;

        if sync_kind == LspTextDocumentSyncKind::None {
            pending_changes.clear();
            *pending_force_full = false;
            synced_text.clone_from(&doc.committed_text);
            return None;
        }

        // If a coalesced batch cancelled out back to the exact wire text (e.g. insert + undo
        // before flush), avoid sending a redundant no-op notification.
        if doc.committed_text == *synced_text {
            pending_changes.clear();
            *pending_force_full = false;
            return None;
        }

        *lsp_version = lsp_version.saturating_add(1);
        synced_text.clone_from(&doc.committed_text);

        let content_changes = if sync_kind == LspTextDocumentSyncKind::Full
            || *pending_force_full
            || pending_changes.is_empty()
        {
            pending_changes.clear();
            *pending_force_full = false;
            vec![LspTextDocumentContentChangeEvent::Full {
                text: synced_text.clone(),
            }]
        } else {
            *pending_force_full = false;
            std::mem::take(pending_changes)
        };

        Some(LspSyncNotification::DidChange {
            uri: uri.clone(),
            version: *lsp_version,
            content_changes,
        })
    }

    /// Flushes queued edits for all tracked documents in deterministic `DocumentId` order.
    pub fn flush_all_pending_edits(&mut self) -> Vec<LspSyncNotification> {
        let mut ids: Vec<DocumentId> = self.documents.keys().copied().collect();
        ids.sort_by_key(|id| id.0);
        let mut out = Vec::new();
        for id in ids {
            if let Some(notif) = self.flush_pending_edits(id) {
                out.push(notif);
            }
        }
        out
    }

    /// Convenience helper: queues byte edits and immediately flushes a single `didChange`.
    pub fn apply_byte_edits(
        &mut self,
        doc_id: DocumentId,
        new_doc_version: u64,
        edits: &[TextByteEdit],
        authoritative_snapshot: Option<&str>,
    ) -> Option<LspSyncNotification> {
        if !self.queue_byte_edits(doc_id, new_doc_version, edits, authoritative_snapshot) {
            return None;
        }
        self.flush_pending_edits(doc_id)
    }

    /// Applies a controlled full-text replacement (e.g. external disk reload or recovery restore)
    /// and emits a version-consecutive `didChange`.
    pub fn apply_full_text_change(
        &mut self,
        doc_id: DocumentId,
        new_doc_version: u64,
        full_text: String,
    ) -> Option<LspSyncNotification> {
        let doc = self.documents.get_mut(&doc_id)?;
        doc.document_version = new_doc_version;
        doc.committed_text = full_text;
        if let SyncMode::Synced {
            line_index,
            pending_changes,
            pending_force_full,
            pending_dirty,
            ..
        } = &mut doc.mode
        {
            *line_index = None;
            pending_changes.clear();
            *pending_force_full = true;
            *pending_dirty = true;
        }
        self.flush_pending_edits(doc_id)
    }

    /// Produces ordered notifications for a completed document save (`didChange` flush + `didSave`).
    ///
    /// - If `is_composing` is `true`, uncommitted IME preedit text MUST NOT be treated as saved;
    ///   returns an empty vector.
    /// - If `saved_version < current document_version` (late save completion after newer edits),
    ///   `didSave` omits `text` even when `save_include_text` is enabled so newer unsaved edits are
    ///   never misrepresented as saved on disk.
    pub fn save_document(
        &mut self,
        doc_id: DocumentId,
        saved_version: u64,
        is_composing: bool,
    ) -> Vec<LspSyncNotification> {
        if is_composing {
            return Vec::new();
        }
        let mut notifications = Vec::new();
        if let Some(change) = self.flush_pending_edits(doc_id) {
            notifications.push(change);
        }
        if !self.sync_capabilities.save {
            return notifications;
        }
        let Some(doc) = self.documents.get(&doc_id) else {
            return notifications;
        };
        if let SyncMode::Synced {
            uri, synced_text, ..
        } = &doc.mode
        {
            let text = if self.sync_capabilities.save_include_text
                && saved_version == doc.document_version
            {
                Some(synced_text.clone())
            } else {
                None
            };
            notifications.push(LspSyncNotification::DidSave {
                uri: uri.clone(),
                text,
            });
        }
        notifications
    }

    /// Removes `doc_id` from the tracker and emits `didClose` if it was synchronized.
    pub fn close_document(&mut self, doc_id: DocumentId) -> Vec<LspSyncNotification> {
        let Some(doc) = self.documents.remove(&doc_id) else {
            return Vec::new();
        };
        if self.path_key_to_doc.get(&doc.path_key) == Some(&doc_id) {
            self.path_key_to_doc.remove(&doc.path_key);
        }
        match doc.mode {
            SyncMode::Synced { uri, .. } => {
                if self.uri_to_doc.get(&uri) == Some(&doc_id) {
                    self.uri_to_doc.remove(&uri);
                }
                if self.sync_capabilities.open_close {
                    vec![LspSyncNotification::DidClose { uri }]
                } else {
                    Vec::new()
                }
            }
            SyncMode::SkippedNonUtf8 { .. } | SyncMode::SkippedUnsupportedLanguage => Vec::new(),
        }
    }

    /// Updates a document's path, encoding, or language ID (e.g. Save As or encoding conversion)
    /// while keeping `DocumentId` stable, emitting `didClose` for the old URI and `didOpen` for
    /// the new URI when applicable.
    pub fn update_document_identity(
        &mut self,
        doc_id: DocumentId,
        new_path: PathBuf,
        new_encoding: TextEncoding,
        new_doc_version: u64,
        latest_committed_text: String,
        language_id_override: Option<String>,
    ) -> (LspDocumentSyncState, Vec<LspSyncNotification>) {
        let mut notifications = self.close_document(doc_id);
        let (state, open_notifs) = self.open_document(LspOpenDocument {
            document_id: doc_id,
            path: new_path,
            encoding: new_encoding,
            document_version: new_doc_version,
            text: latest_committed_text,
            language_id_override,
        });
        notifications.extend(open_notifs);
        (state, notifications)
    }

    /// Re-initializes the tracker for a restarted `clangd` session (or switched target/config)
    /// and emits ordered `didOpen` notifications for every open eligible document using its latest
    /// in-memory committed text (preserving unsaved edits!).
    pub fn reset_for_restarted_session(
        &mut self,
        new_target: LspTargetStamp,
        new_position_encoding: LspPositionEncoding,
        new_sync_capabilities: LspTextDocumentSyncCapabilities,
    ) -> Vec<LspSyncNotification> {
        self.target_stamp = new_target;
        self.position_encoding = new_position_encoding;
        self.sync_capabilities = new_sync_capabilities;
        self.uri_to_doc.clear();

        let mut ids: Vec<DocumentId> = self.documents.keys().copied().collect();
        ids.sort_by_key(|id| id.0);

        let mut notifications = Vec::new();
        for id in ids {
            let (clean_path, encoding, lang_override, committed_text) = {
                let doc = &self.documents[&id];
                (
                    doc.path.clone(),
                    doc.encoding,
                    doc.language_id_override.clone(),
                    doc.committed_text.clone(),
                )
            };
            let (new_mode, open_notif) = self.build_initial_mode(
                &clean_path,
                encoding,
                lang_override.as_deref(),
                &committed_text,
            );
            if let Some(notif) = open_notif {
                notifications.push(notif);
            }
            if let Some(doc) = self.documents.get_mut(&id) {
                doc.mode = new_mode;
                if let Some(uri) = doc.active_uri() {
                    self.uri_to_doc.insert(uri.to_string(), id);
                }
            }
        }
        notifications
    }

    /// Prepares an outgoing document-scoped request (`completion`, `hover`, `definition`, etc.):
    /// 1. Flushes any pending edits for `doc_id` first so the server sees the exact current buffer;
    /// 2. Allocates a strictly increasing `request_seq` recorded under `(doc_id, kind)`;
    /// 3. Returns the immutable `LspDocumentStamp` plus any flush `DidChange` notification that
    ///    MUST be sent before the request.
    pub fn begin_request(
        &mut self,
        doc_id: DocumentId,
        kind: LspRequestKind,
    ) -> Option<(LspDocumentStamp, Option<LspSyncNotification>)> {
        let flush_notif = self.flush_pending_edits(doc_id);
        let target = self.target_stamp.clone();
        let next_seq = self.next_request_seq.saturating_add(1);
        let doc = self.documents.get_mut(&doc_id)?;
        let SyncMode::Synced {
            uri,
            lsp_version,
            latest_request_seq,
            ..
        } = &mut doc.mode
        else {
            return None;
        };

        self.next_request_seq = next_seq;
        latest_request_seq.insert(kind.clone(), next_seq);

        let stamp = LspDocumentStamp {
            target,
            document_id: doc.document_id,
            uri: uri.clone(),
            document_version: doc.document_version,
            lsp_version: *lsp_version,
            request_kind: kind,
            request_seq: next_seq,
        };
        Some((stamp, flush_notif))
    }

    /// Verifies whether a response for `stamp` is still fresh for the current workspace, session,
    /// target, document version, LSP version, and request sequence.
    pub fn check_response_freshness(&self, stamp: &LspDocumentStamp) -> LspFreshnessVerdict {
        if stamp.target.workspace_id != self.target_stamp.workspace_id
            || stamp.target.workspace_epoch != self.target_stamp.workspace_epoch
        {
            return LspFreshnessVerdict::StaleWorkspace;
        }
        if stamp.target.session_id != self.target_stamp.session_id {
            return LspFreshnessVerdict::StaleSession;
        }
        if stamp.target.target_key != self.target_stamp.target_key {
            return LspFreshnessVerdict::StaleTarget;
        }
        let Some(doc) = self.documents.get(&stamp.document_id) else {
            return LspFreshnessVerdict::DocumentNotTracked;
        };
        let SyncMode::Synced {
            uri,
            lsp_version,
            latest_request_seq,
            ..
        } = &doc.mode
        else {
            return LspFreshnessVerdict::DocumentNotSynced;
        };
        if *uri != stamp.uri {
            return LspFreshnessVerdict::StaleUri;
        }
        if doc.document_version != stamp.document_version {
            return LspFreshnessVerdict::StaleDocumentVersion {
                expected: doc.document_version,
                got: stamp.document_version,
            };
        }
        if *lsp_version != stamp.lsp_version {
            return LspFreshnessVerdict::StaleLspVersion {
                expected: *lsp_version,
                got: stamp.lsp_version,
            };
        }
        if let Some(&latest) = latest_request_seq.get(&stamp.request_kind)
            && stamp.request_seq < latest
        {
            return LspFreshnessVerdict::SupersededRequest {
                latest_seq: latest,
                got_seq: stamp.request_seq,
            };
        }
        LspFreshnessVerdict::Fresh
    }

    /// Verifies whether an incoming `textDocument/publishDiagnostics` notification is fresh for
    /// the active workspace, session, target, and (when open) the document's current `lsp_version`.
    pub fn check_publish_diagnostics_freshness(
        &self,
        session_id: LspSessionId,
        workspace_id: WorkspaceId,
        workspace_epoch: WorkspaceEpoch,
        target_key: Option<&str>,
        uri: &str,
        diagnostic_version: Option<i32>,
    ) -> LspFreshnessVerdict {
        if workspace_id != self.target_stamp.workspace_id
            || workspace_epoch != self.target_stamp.workspace_epoch
        {
            return LspFreshnessVerdict::StaleWorkspace;
        }
        if session_id != self.target_stamp.session_id {
            return LspFreshnessVerdict::StaleSession;
        }
        if target_key != self.target_stamp.target_key.as_deref() {
            return LspFreshnessVerdict::StaleTarget;
        }
        if let Some(doc_id) = self.uri_to_doc.get(uri)
            && let Some(doc) = self.documents.get(doc_id)
            && let SyncMode::Synced { lsp_version, .. } = &doc.mode
            && let Some(ver) = diagnostic_version
            && ver != *lsp_version
        {
            return LspFreshnessVerdict::StaleLspVersion {
                expected: *lsp_version,
                got: ver,
            };
        }
        LspFreshnessVerdict::Fresh
    }

    fn build_initial_mode(
        &self,
        clean_path: &Path,
        encoding: TextEncoding,
        language_id_override: Option<&str>,
        text: &str,
    ) -> (SyncMode, Option<LspSyncNotification>) {
        if !encoding.is_utf8() {
            let note = encoding
                .lsp_compatibility_note()
                .unwrap_or_else(|| crate::tr!("core.document.lsp_non_utf8_note"));
            return (SyncMode::SkippedNonUtf8 { note }, None);
        }

        let language_id = language_id_override
            .map(ToOwned::to_owned)
            .or_else(|| lsp_language_id_for_path(clean_path).map(ToOwned::to_owned));
        let Some(language_id) = language_id else {
            return (SyncMode::SkippedUnsupportedLanguage, None);
        };

        let uri = path_to_file_uri(clean_path);
        let initial_version = 1i32;
        let notif = self
            .sync_capabilities
            .open_close
            .then(|| LspSyncNotification::DidOpen {
                uri: uri.clone(),
                language_id: language_id.clone(),
                version: initial_version,
                text: text.to_string(),
            });

        (
            SyncMode::Synced {
                uri,
                language_id,
                lsp_version: initial_version,
                synced_text: text.to_string(),
                line_index: None,
                pending_changes: Vec::new(),
                pending_force_full: false,
                pending_dirty: false,
                latest_request_seq: HashMap::new(),
            },
            notif,
        )
    }
}

/// Replace from an authoritative snapshot or apply sequential edits at valid UTF-8 boundaries.
pub fn apply_byte_edits_with_fallback(
    target: &mut String,
    edits: &[TextByteEdit],
    authoritative_snapshot: Option<&str>,
) {
    if let Some(snap) = authoritative_snapshot {
        target.clear();
        target.push_str(snap);
        return;
    }
    for edit in edits {
        if edit.start_byte <= edit.old_end_byte
            && edit.old_end_byte <= target.len()
            && target.is_char_boundary(edit.start_byte)
            && target.is_char_boundary(edit.old_end_byte)
        {
            target.replace_range(edit.start_byte..edit.old_end_byte, &edit.new_text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lsp::parse_initialize_result;

    fn sample_target(session: u64, epoch: u64, target_key: Option<&str>) -> LspTargetStamp {
        LspTargetStamp {
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(epoch),
            session_id: LspSessionId(session),
            target_key: target_key.map(ToOwned::to_owned),
        }
    }

    #[test]
    fn incremental_and_coalesced_unicode_edits_replay_byte_identical_with_consecutive_versions() {
        for encoding in [
            LspPositionEncoding::Utf16,
            LspPositionEncoding::Utf8,
            LspPositionEncoding::Utf32,
        ] {
            let mut tracker = LspDocumentSyncTracker::new(
                sample_target(1, 1, Some("debug-stm32f4")),
                encoding,
                LspTextDocumentSyncCapabilities::default(),
            );
            let initial = "/* 中文注释 😀 */\nint main(void) {\n    return 0;\n}\n";
            let (state, open_notifs) = tracker.open_document(LspOpenDocument {
                document_id: DocumentId(10),
                path: PathBuf::from(r"E:\工程\src\main.c"),
                encoding: TextEncoding::Utf8 { bom: false },
                document_version: 0,
                text: initial.to_string(),
                language_id_override: None,
            });
            assert!(matches!(
                state,
                LspDocumentSyncState::Synced { lsp_version: 1, .. }
            ));
            assert_eq!(open_notifs.len(), 1);

            // Simulate server mirror buffer starting from didOpen text.
            let mut server_buffer = match &open_notifs[0] {
                LspSyncNotification::DidOpen { text, version, .. } => {
                    assert_eq!(*version, 1);
                    text.clone()
                }
                other => panic!("expected DidOpen, got {other:?}"),
            };

            // Batch 3 consecutive edits (multi-line insert with CJK + emoji, replace, delete)
            // into a single coalesced didChange (version 1 -> 2).
            let mut client_text = initial.to_string();
            let pos1 = client_text.find("return 0;").unwrap();
            let e1 = TextByteEdit::new(pos1, pos1, "volatile int 计数 = 1; // 🚀\n    ");
            client_text.replace_range(e1.start_byte..e1.old_end_byte, &e1.new_text);
            tracker.queue_byte_edits(DocumentId(10), 1, &[e1], Some(&client_text));

            let pos2 = client_text.find("😀").unwrap();
            let e2 = TextByteEdit::new(pos2, pos2 + "😀".len(), "🔥中文");
            client_text.replace_range(e2.start_byte..e2.old_end_byte, &e2.new_text);
            tracker.queue_byte_edits(DocumentId(10), 2, &[e2], Some(&client_text));

            let pos3 = client_text.find("return 0;").unwrap();
            let e3 = TextByteEdit::new(pos3, pos3 + "return 0;".len(), "return 计数;");
            client_text.replace_range(e3.start_byte..e3.old_end_byte, &e3.new_text);
            tracker.queue_byte_edits(DocumentId(10), 3, &[e3], Some(&client_text));

            let change = tracker
                .flush_pending_edits(DocumentId(10))
                .expect("coalesced didChange");
            match &change {
                LspSyncNotification::DidChange {
                    version,
                    content_changes,
                    ..
                } => {
                    assert_eq!(*version, 2, "coalesced batch must advance version 1 -> 2");
                    assert_eq!(content_changes.len(), 3);
                    for c in content_changes {
                        assert!(matches!(
                            c,
                            LspTextDocumentContentChangeEvent::Incremental { .. }
                        ));
                        apply_lsp_content_change(&mut server_buffer, c, encoding);
                    }
                }
                other => panic!("expected DidChange, got {other:?}"),
            }
            assert_eq!(server_buffer, client_text);
            assert_eq!(
                tracker.synced_text(DocumentId(10)),
                Some(client_text.as_str())
            );
            assert_eq!(tracker.lsp_version(DocumentId(10)), Some(2));
        }
    }

    #[test]
    fn partial_batches_and_snapshot_recovery_keep_following_ranges_in_sync() {
        let id = DocumentId(1);
        let enc = LspPositionEncoding::Utf16;
        let mut tracker = LspDocumentSyncTracker::new(
            sample_target(1, 1, None),
            enc,
            LspTextDocumentSyncCapabilities::default(),
        );
        tracker.open_document(LspOpenDocument {
            document_id: id,
            path: PathBuf::from(r"E:\p\a.c"),
            encoding: TextEncoding::Utf8 { bom: false },
            document_version: 0,
            text: "中".into(),
            language_id_override: None,
        });

        // A split UTF-8 character in the middle must not replay the preceding insertion.
        let edits = [
            TextByteEdit::new(0, 0, "a\n"),
            TextByteEdit::new(3, 4, "!"),
            TextByteEdit::new(5, 5, "b"),
        ];
        let change = tracker.apply_byte_edits(id, 1, &edits, None).unwrap();
        let LspSyncNotification::DidChange {
            content_changes, ..
        } = change
        else {
            panic!()
        };
        assert_eq!(
            content_changes,
            [LspTextDocumentContentChangeEvent::Full {
                text: "a\n中b".into()
            }]
        );

        // Replace line breaks behind a previously built index, then use it again.
        for (version, snapshot, edits) in [
            (2, "\n\n😀", vec![TextByteEdit::new(0, 1, "x")]),
            (4, "中\n", vec![]),
            (6, "one\ntwo\n三", vec![]),
        ] {
            if version == 6 {
                tracker.apply_full_text_change(id, version, snapshot.into());
            } else {
                tracker.apply_byte_edits(id, version, &edits, Some(snapshot));
            }
            let mut mirror = snapshot.to_string();
            let end = snapshot.len();
            let batch = [
                TextByteEdit::new(end, end, "a\n"),
                TextByteEdit::new(end + 2, end + 2, "b"),
            ];
            let change = tracker
                .apply_byte_edits(id, version + 1, &batch, None)
                .unwrap();
            let LspSyncNotification::DidChange {
                content_changes, ..
            } = change
            else {
                panic!()
            };
            assert_eq!(content_changes.len(), 2);
            for change in content_changes {
                apply_lsp_content_change(&mut mirror, &change, enc);
            }
            assert_eq!(mirror, format!("{snapshot}a\nb"));
            assert_eq!(tracker.synced_text(id), Some(mirror.as_str()));
        }
    }

    #[test]
    fn coalescing_limit_and_invalid_offsets_fall_back_to_controlled_full_sync() {
        let mut tracker = LspDocumentSyncTracker::new(
            sample_target(1, 1, None),
            LspPositionEncoding::Utf16,
            LspTextDocumentSyncCapabilities::default(),
        )
        .with_coalescing_policy(LspSyncCoalescingPolicy {
            max_incremental_edits_per_change: 2,
        });

        tracker.open_document(LspOpenDocument {
            document_id: DocumentId(1),
            path: PathBuf::from(r"E:\p\a.c"),
            encoding: TextEncoding::Utf8 { bom: false },
            document_version: 0,
            text: "abc".to_string(),
            language_id_override: None,
        });

        // 3 queued edits exceed max_incremental_edits_per_change (= 2) -> controlled Full sync.
        tracker.queue_byte_edits(
            DocumentId(1),
            1,
            &[TextByteEdit::new(3, 3, "1")],
            Some("abc1"),
        );
        tracker.queue_byte_edits(
            DocumentId(1),
            2,
            &[TextByteEdit::new(4, 4, "2")],
            Some("abc12"),
        );
        tracker.queue_byte_edits(
            DocumentId(1),
            3,
            &[TextByteEdit::new(5, 5, "3")],
            Some("abc123"),
        );

        let notif = tracker.flush_pending_edits(DocumentId(1)).unwrap();
        match notif {
            LspSyncNotification::DidChange {
                version,
                content_changes,
                ..
            } => {
                assert_eq!(version, 2);
                assert_eq!(
                    content_changes,
                    vec![LspTextDocumentContentChangeEvent::Full {
                        text: "abc123".to_string()
                    }]
                );
            }
            other => panic!("expected Full DidChange, got {other:?}"),
        }

        // Invalid byte boundary with authoritative snapshot falls back cleanly without panicking.
        let notif2 = tracker
            .apply_byte_edits(
                DocumentId(1),
                4,
                &[TextByteEdit::new(999, 1000, "bad")],
                Some("recovered 中文"),
            )
            .unwrap();
        match notif2 {
            LspSyncNotification::DidChange {
                version,
                content_changes,
                ..
            } => {
                assert_eq!(version, 3);
                assert_eq!(
                    content_changes,
                    vec![LspTextDocumentContentChangeEvent::Full {
                        text: "recovered 中文".to_string()
                    }]
                );
            }
            other => panic!("expected Full fallback, got {other:?}"),
        }
    }

    #[test]
    fn non_utf8_skips_sync_until_converted_and_ime_composing_blocks_did_save() {
        let mut tracker = LspDocumentSyncTracker::new(
            sample_target(1, 1, None),
            LspPositionEncoding::Utf16,
            LspTextDocumentSyncCapabilities {
                open_close: true,
                change: LspTextDocumentSyncKind::Incremental,
                save: true,
                save_include_text: true,
            },
        );

        let (state, notifs) = tracker.open_document(LspOpenDocument {
            document_id: DocumentId(7),
            path: PathBuf::from(r"E:\p\legacy.c"),
            encoding: TextEncoding::Gbk,
            document_version: 0,
            text: "// GBK 注释\nint a = 1;\n".to_string(),
            language_id_override: None,
        });
        assert!(matches!(
            state,
            LspDocumentSyncState::SkippedNonUtf8 {
                encoding: TextEncoding::Gbk,
                ..
            }
        ));
        assert!(notifs.is_empty());
        assert_eq!(
            tracker.document_binding(DocumentId(7)),
            Some(DocumentLspBinding {
                synced_version: None,
                utf8_compatible: false,
            })
        );

        // User converts encoding to UTF-8 (or Save As UTF-8) -> didOpen fires automatically.
        let (state2, notifs2) = tracker.update_document_identity(
            DocumentId(7),
            PathBuf::from(r"E:\p\legacy_utf8.c"),
            TextEncoding::Utf8 { bom: false },
            1,
            "// 已转 UTF-8 🚀\nint a = 1;\n".to_string(),
            None,
        );
        assert!(matches!(
            state2,
            LspDocumentSyncState::Synced { lsp_version: 1, .. }
        ));
        assert_eq!(notifs2.len(), 1);
        assert!(matches!(notifs2[0], LspSyncNotification::DidOpen { .. }));

        // While IME composition is active, save_document MUST NOT emit didSave.
        assert!(tracker.save_document(DocumentId(7), 1, true).is_empty());

        // Late save completion (saved_version 0 < doc_version 1) omits text in didSave.
        let late_save = tracker.save_document(DocumentId(7), 0, false);
        assert_eq!(late_save.len(), 1);
        assert!(matches!(
            &late_save[0],
            LspSyncNotification::DidSave { text: None, .. }
        ));

        // Up-to-date save includes text when server requested save_include_text.
        let fresh_save = tracker.save_document(DocumentId(7), 1, false);
        assert_eq!(fresh_save.len(), 1);
        assert!(matches!(
            &fresh_save[0],
            LspSyncNotification::DidSave { text: Some(_), .. }
        ));
    }

    #[test]
    fn stale_and_out_of_order_responses_and_crash_restart_resync_are_enforced() {
        let mut tracker = LspDocumentSyncTracker::new(
            sample_target(1, 1, Some("stm32f4-debug")),
            LspPositionEncoding::Utf16,
            LspTextDocumentSyncCapabilities::default(),
        );
        tracker.open_document(LspOpenDocument {
            document_id: DocumentId(42),
            path: PathBuf::from(r"E:\proj\main.c"),
            encoding: TextEncoding::Utf8 { bom: false },
            document_version: 0,
            text: "int main(void) { return 0; }\n".to_string(),
            language_id_override: None,
        });

        // Two requests of the same kind at the same version: #2 supersedes #1.
        let (req1, _) = tracker
            .begin_request(DocumentId(42), LspRequestKind::Completion)
            .unwrap();
        let (req2, _) = tracker
            .begin_request(DocumentId(42), LspRequestKind::Completion)
            .unwrap();
        let (hover1, _) = tracker
            .begin_request(DocumentId(42), LspRequestKind::Hover)
            .unwrap();

        assert_eq!(
            tracker.check_response_freshness(&req1),
            LspFreshnessVerdict::SupersededRequest {
                latest_seq: req2.request_seq,
                got_seq: req1.request_seq,
            }
        );
        assert_eq!(
            tracker.check_response_freshness(&req2),
            LspFreshnessVerdict::Fresh
        );
        assert_eq!(
            tracker.check_response_freshness(&hover1),
            LspFreshnessVerdict::Fresh
        );

        // Unsaved edit advances doc_version 0 -> 1 and lsp_version 1 -> 2, invalidating req2 & hover1.
        let edit = TextByteEdit::new(24, 25, "1");
        let _ = tracker.apply_byte_edits(
            DocumentId(42),
            1,
            &[edit],
            Some("int main(void) { return 1; }\n"),
        );
        assert_eq!(
            tracker.check_response_freshness(&req2),
            LspFreshnessVerdict::StaleDocumentVersion {
                expected: 1,
                got: 0
            }
        );
        assert_eq!(
            tracker.check_publish_diagnostics_freshness(
                LspSessionId(1),
                WorkspaceId(1),
                WorkspaceEpoch(1),
                Some("stm32f4-debug"),
                &req2.uri,
                Some(1),
            ),
            LspFreshnessVerdict::StaleLspVersion {
                expected: 2,
                got: 1
            }
        );
        assert_eq!(
            tracker.check_publish_diagnostics_freshness(
                LspSessionId(1),
                WorkspaceId(1),
                WorkspaceEpoch(1),
                Some("stm32f4-debug"),
                &req2.uri,
                Some(2),
            ),
            LspFreshnessVerdict::Fresh
        );

        // Simulate clangd crash & restart (new session_id = 2, negotiated utf-8):
        // unsaved edit ("return 1;") must be preserved in re-synced didOpen(version = 1).
        let resync = tracker.reset_for_restarted_session(
            sample_target(2, 1, Some("stm32f4-debug")),
            LspPositionEncoding::Utf8,
            LspTextDocumentSyncCapabilities::default(),
        );
        assert_eq!(resync.len(), 1);
        match &resync[0] {
            LspSyncNotification::DidOpen { version, text, .. } => {
                assert_eq!(*version, 1);
                assert_eq!(text, "int main(void) { return 1; }\n");
            }
            other => panic!("expected DidOpen on restart, got {other:?}"),
        }
        assert_eq!(
            tracker.check_response_freshness(&req2),
            LspFreshnessVerdict::StaleSession
        );
    }

    #[test]
    fn parses_initialize_text_document_sync_numeric_and_object_forms() {
        let numeric_full = json!({
            "capabilities": {
                "positionEncoding": "utf-16",
                "textDocumentSync": 1
            }
        });
        let s1 = parse_initialize_result(&numeric_full);
        assert_eq!(s1.text_document_sync.change, LspTextDocumentSyncKind::Full);
        assert!(s1.text_document_sync.open_close);
        assert!(s1.text_document_sync.save);

        let object_inc = json!({
            "capabilities": {
                "positionEncoding": "utf-8",
                "textDocumentSync": {
                    "openClose": true,
                    "change": 2,
                    "save": { "includeText": true }
                }
            }
        });
        let s2 = parse_initialize_result(&object_inc);
        assert_eq!(s2.position_encoding, LspPositionEncoding::Utf8);
        assert_eq!(
            s2.text_document_sync.change,
            LspTextDocumentSyncKind::Incremental
        );
        assert!(s2.text_document_sync.open_close);
        assert!(s2.text_document_sync.save);
        assert!(s2.text_document_sync.save_include_text);
    }
}
