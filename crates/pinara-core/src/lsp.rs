use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::build::LogBufferLimits;
use crate::lsp_features::{LspServerFeatureCapabilities, parse_server_feature_capabilities};
use crate::workspace::strip_windows_verbatim_prefix;

/// Default upper bound for a single LSP header block (including `\r\n\r\n`).
pub const DEFAULT_LSP_MAX_HEADER_BYTES: usize = 8 * 1024;
/// Default upper bound for a single LSP message body (16 MiB).
pub const DEFAULT_LSP_MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
/// Default timeout for LSP `initialize` handshake.
pub const DEFAULT_LSP_STARTUP_TIMEOUT_SECS: u64 = 15;
/// Default timeout for an ordinary LSP request.
pub const DEFAULT_LSP_REQUEST_TIMEOUT_SECS: u64 = 15;
/// Default timeout for graceful `shutdown` before forcing termination.
pub const DEFAULT_LSP_SHUTDOWN_TIMEOUT_SECS: u64 = 3;
/// Default grace window waiting for child exit after `exit` notification or termination.
pub const DEFAULT_LSP_KILL_GRACE_MS: u64 = 1_500;

/// Monotonic identifier for a single language server process session.
///
/// Paired with `WorkspaceId` and `WorkspaceEpoch` so stale responses/events from a
/// previous server instance or previous workspace can never pollute current UI state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LspSessionId(pub u64);

/// Negotiated LSP character offset encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum LspPositionEncoding {
    /// Required default per LSP 3.17 specification when server does not specify one.
    #[default]
    Utf16,
    Utf8,
    Utf32,
}

impl LspPositionEncoding {
    pub fn as_lsp_str(self) -> &'static str {
        match self {
            Self::Utf16 => "utf-16",
            Self::Utf8 => "utf-8",
            Self::Utf32 => "utf-32",
        }
    }

    pub fn from_lsp_str(value: &str) -> Option<Self> {
        if value.eq_ignore_ascii_case("utf-16") {
            Some(Self::Utf16)
        } else if value.eq_ignore_ascii_case("utf-8") {
            Some(Self::Utf8)
        } else if value.eq_ignore_ascii_case("utf-32") {
            Some(Self::Utf32)
        } else {
            None
        }
    }
}

/// Language service lifecycle status displayed in the workbench status bar.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LspLifecycleStatus {
    /// No active language server; tree-sitter syntax highlighting remains available.
    #[default]
    SyntaxHighlightOnly,
    /// Spawning server process and performing `initialize` / `initialized` handshake.
    Starting,
    /// Language server is running and indexing compilation database / headers.
    Indexing,
    /// Language server initialized and ready for requests.
    Ready,
    /// Graceful `shutdown` / `exit` sequence in progress.
    ShuttingDown,
    /// Cleanly stopped.
    Stopped,
    /// Spawn, handshake, framing, or unexpected exit failure.
    Failed { reason: String },
}

impl LspLifecycleStatus {
    pub fn label(&self) -> &'static str {
        match self {
            Self::SyntaxHighlightOnly => crate::tr!("core.lsp.status_syntax_highlight_only"),
            Self::Starting => crate::tr!("core.lsp.status_starting"),
            Self::Indexing => crate::tr!("core.lsp.status_indexing"),
            Self::Ready => crate::tr!("core.lsp.status_ready"),
            Self::ShuttingDown => crate::tr!("core.lsp.status_shutting_down"),
            Self::Stopped => crate::tr!("core.lsp.status_stopped"),
            Self::Failed { .. } => crate::tr!("core.lsp.status_failed"),
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(self, Self::Starting | Self::Indexing | Self::Ready)
    }
}

/// Byte limits enforced by `LspFrameDecoder` to prevent unbounded memory growth on malformed stdout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspFramingLimits {
    pub max_header_bytes: usize,
    pub max_message_bytes: usize,
}

impl Default for LspFramingLimits {
    fn default() -> Self {
        Self {
            max_header_bytes: DEFAULT_LSP_MAX_HEADER_BYTES,
            max_message_bytes: DEFAULT_LSP_MAX_MESSAGE_BYTES,
        }
    }
}

/// Byte-level LSP Base Protocol framing errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LspFramingError {
    HeaderTooLarge { limit: usize },

    HeaderInvalidUtf8,

    MalformedHeaderLine { line: String },

    MissingContentLength,

    DuplicateContentLength { first: usize, second: usize },

    InvalidContentLength { raw: String },

    MessageTooLarge { content_length: usize, limit: usize },

    UnexpectedEofInHeader { buffered_bytes: usize },

    UnexpectedEofInBody { expected: usize, received: usize },
}

impl fmt::Display for LspFramingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HeaderTooLarge { limit } => f.write_str(&crate::tr!(
                "core.lsp.framing_header_too_large",
                limit = limit
            )),
            Self::HeaderInvalidUtf8 => {
                f.write_str(crate::tr!("core.lsp.framing_header_invalid_utf8"))
            }
            Self::MalformedHeaderLine { line } => f.write_str(&crate::tr!(
                "core.lsp.framing_malformed_header_line",
                line = format!("{line:?}")
            )),
            Self::MissingContentLength => {
                f.write_str(crate::tr!("core.lsp.framing_missing_content_length"))
            }
            Self::DuplicateContentLength { first, second } => f.write_str(&crate::tr!(
                "core.lsp.framing_duplicate_content_length",
                first = first,
                second = second
            )),
            Self::InvalidContentLength { raw } => f.write_str(&crate::tr!(
                "core.lsp.framing_invalid_content_length",
                raw = format!("{raw:?}")
            )),
            Self::MessageTooLarge {
                content_length,
                limit,
            } => f.write_str(&crate::tr!(
                "core.lsp.framing_message_too_large",
                content_length = content_length,
                limit = limit
            )),
            Self::UnexpectedEofInHeader { buffered_bytes } => f.write_str(&crate::tr!(
                "core.lsp.framing_unexpected_eof_in_header",
                buffered_bytes = buffered_bytes
            )),
            Self::UnexpectedEofInBody { expected, received } => f.write_str(&crate::tr!(
                "core.lsp.framing_unexpected_eof_in_body",
                expected = expected,
                received = received
            )),
        }
    }
}

impl std::error::Error for LspFramingError {}

/// Structured LSP protocol, configuration, and lifecycle errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LspError {
    Framing(LspFramingError),
    UnsyncedDocument,

    InvalidJson {
        message: String,
    },

    InvalidMessage {
        message: String,
    },

    InvalidConfig {
        message: String,
    },

    SpawnFailed {
        executable: String,
        message: String,
    },

    Io {
        message: String,
    },

    Timeout {
        method: String,
        timeout_ms: u64,
    },

    Cancelled {
        method: String,
    },

    RpcError {
        code: i64,
        message: String,
        data: Option<Value>,
    },

    ServerExited {
        detail: String,
    },

    TransportClosed {
        detail: String,
    },
}

impl fmt::Display for LspError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Framing(err) => fmt::Display::fmt(err, f),
            Self::UnsyncedDocument => f.write_str(crate::tr!("core.lsp.unsynced_document")),
            Self::InvalidJson { message } => {
                f.write_str(&crate::tr!("core.lsp.err_invalid_json", message = message))
            }
            Self::InvalidMessage { message } => f.write_str(&crate::tr!(
                "core.lsp.err_invalid_message",
                message = message
            )),
            Self::InvalidConfig { message } => f.write_str(&crate::tr!(
                "core.lsp.err_invalid_config",
                message = message
            )),
            Self::SpawnFailed {
                executable,
                message,
            } => f.write_str(&crate::tr!(
                "core.lsp.err_spawn_failed",
                executable = executable,
                message = message
            )),
            Self::Io { message } => f.write_str(&crate::tr!("core.lsp.err_io", message = message)),
            Self::Timeout { method, timeout_ms } => f.write_str(&crate::tr!(
                "core.lsp.err_timeout",
                method = method,
                timeout_ms = timeout_ms
            )),
            Self::Cancelled { method } => {
                f.write_str(&crate::tr!("core.lsp.err_cancelled", method = method))
            }
            Self::RpcError { code, message, .. } => f.write_str(&crate::tr!(
                "core.lsp.err_rpc_error",
                code = code,
                message = message
            )),
            Self::ServerExited { detail } => {
                f.write_str(&crate::tr!("core.lsp.err_server_exited", detail = detail))
            }
            Self::TransportClosed { detail } => f.write_str(&crate::tr!(
                "core.lsp.err_transport_closed",
                detail = detail
            )),
        }
    }
}

impl std::error::Error for LspError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Framing(err) => err.source(),
            _ => None,
        }
    }
}

impl From<LspFramingError> for LspError {
    fn from(err: LspFramingError) -> Self {
        Self::Framing(err)
    }
}

impl From<JsonRpcError> for LspError {
    fn from(err: JsonRpcError) -> Self {
        Self::RpcError {
            code: err.code,
            message: err.message,
            data: err.data,
        }
    }
}

/// Encodes a raw UTF-8 JSON payload into an LSP Base Protocol frame using exact byte length.
pub fn encode_lsp_frame(payload: &[u8]) -> Vec<u8> {
    let header = format!("Content-Length: {}\r\n\r\n", payload.len());
    let mut out = Vec::with_capacity(header.len() + payload.len());
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(payload);
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecoderState {
    ReadingHeader,
    ReadingBody { content_length: usize },
}

/// Incremental, byte-exact LSP Base Protocol (`Content-Length`) frame decoder.
///
/// Handles arbitrary fragmentation (1-byte chunks, split headers, split `\r\n\r\n`,
/// split multi-byte UTF-8 payloads) as well as multiple coalesced frames in a single chunk.
#[derive(Debug, Clone)]
pub struct LspFrameDecoder {
    limits: LspFramingLimits,
    buffer: Vec<u8>,
    read_pos: usize,
    state: DecoderState,
}

impl Default for LspFrameDecoder {
    fn default() -> Self {
        Self::new(LspFramingLimits::default())
    }
}

impl LspFrameDecoder {
    pub fn new(limits: LspFramingLimits) -> Self {
        Self {
            limits: LspFramingLimits {
                max_header_bytes: limits.max_header_bytes.max(32),
                max_message_bytes: limits.max_message_bytes.max(1),
            },
            buffer: Vec::new(),
            read_pos: 0,
            state: DecoderState::ReadingHeader,
        }
    }

    pub fn limits(&self) -> LspFramingLimits {
        self.limits
    }

    /// Number of currently buffered, unconsumed bytes.
    pub fn buffered_len(&self) -> usize {
        self.buffer.len().saturating_sub(self.read_pos)
    }

    /// Appends raw bytes read from the server's `stdout` pipe.
    pub fn push(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.compact_if_needed();
        self.buffer.extend_from_slice(bytes);
    }

    /// Attempts to decode the next complete frame payload (exact bytes) from buffered data.
    ///
    /// Returns:
    /// - `Ok(Some(payload))` when a full frame has been decoded (call repeatedly in a loop to
    ///   drain all coalesced frames from the buffer);
    /// - `Ok(None)` when more bytes are required;
    /// - `Err(LspFramingError)` on protocol violations or limit breaches.
    pub fn next_frame(&mut self) -> Result<Option<Vec<u8>>, LspFramingError> {
        loop {
            match self.state {
                DecoderState::ReadingHeader => {
                    let unread = &self.buffer[self.read_pos..];
                    let Some(sep_pos) = find_header_end(unread) else {
                        if unread.len() > self.limits.max_header_bytes {
                            return Err(LspFramingError::HeaderTooLarge {
                                limit: self.limits.max_header_bytes,
                            });
                        }
                        return Ok(None);
                    };

                    let header_block_len = sep_pos + 4;
                    if header_block_len > self.limits.max_header_bytes {
                        return Err(LspFramingError::HeaderTooLarge {
                            limit: self.limits.max_header_bytes,
                        });
                    }

                    let content_length = parse_lsp_headers(&unread[..sep_pos])?;
                    if content_length > self.limits.max_message_bytes {
                        return Err(LspFramingError::MessageTooLarge {
                            content_length,
                            limit: self.limits.max_message_bytes,
                        });
                    }

                    self.read_pos += header_block_len;
                    self.state = DecoderState::ReadingBody { content_length };
                    self.compact_if_needed();
                }
                DecoderState::ReadingBody { content_length } => {
                    let unread = &self.buffer[self.read_pos..];
                    if unread.len() < content_length {
                        return Ok(None);
                    }

                    let payload = unread[..content_length].to_vec();
                    self.read_pos += content_length;
                    self.state = DecoderState::ReadingHeader;
                    self.compact_if_needed();
                    return Ok(Some(payload));
                }
            }
        }
    }

    /// Validates whether EOF occurred cleanly on a frame boundary.
    pub fn finish_eof(&self) -> Result<(), LspFramingError> {
        match self.state {
            DecoderState::ReadingHeader => {
                let remaining = self.buffered_len();
                if remaining == 0 {
                    Ok(())
                } else {
                    Err(LspFramingError::UnexpectedEofInHeader {
                        buffered_bytes: remaining,
                    })
                }
            }
            DecoderState::ReadingBody { content_length } => {
                Err(LspFramingError::UnexpectedEofInBody {
                    expected: content_length,
                    received: self.buffered_len(),
                })
            }
        }
    }

    fn compact_if_needed(&mut self) {
        if self.read_pos == 0 {
            return;
        }
        if self.read_pos >= self.buffer.len() {
            self.buffer.clear();
            self.read_pos = 0;
        } else if self.read_pos >= 4096 && self.read_pos * 2 >= self.buffer.len() {
            self.buffer.drain(..self.read_pos);
            self.read_pos = 0;
        }
    }
}

fn find_header_end(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|w| w == b"\r\n\r\n")
}

fn parse_lsp_headers(header_bytes: &[u8]) -> Result<usize, LspFramingError> {
    let header_str =
        std::str::from_utf8(header_bytes).map_err(|_| LspFramingError::HeaderInvalidUtf8)?;
    if header_str.is_empty() {
        return Err(LspFramingError::MissingContentLength);
    }

    let mut content_length: Option<usize> = None;
    for line in header_str.split("\r\n") {
        if line.is_empty() || line.contains('\r') || line.contains('\n') {
            return Err(LspFramingError::MalformedHeaderLine {
                line: line.to_string(),
            });
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(LspFramingError::MalformedHeaderLine {
                line: line.to_string(),
            });
        };
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_graphic() && b != b':') {
            return Err(LspFramingError::MalformedHeaderLine {
                line: line.to_string(),
            });
        }

        if name.eq_ignore_ascii_case("content-length") {
            let raw = value.trim_matches(|c| c == ' ' || c == '\t');
            if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
                return Err(LspFramingError::InvalidContentLength {
                    raw: raw.to_string(),
                });
            }
            let parsed =
                raw.parse::<usize>()
                    .map_err(|_| LspFramingError::InvalidContentLength {
                        raw: raw.to_string(),
                    })?;
            if let Some(first) = content_length {
                return Err(LspFramingError::DuplicateContentLength {
                    first,
                    second: parsed,
                });
            }
            content_length = Some(parsed);
        }
    }

    content_length.ok_or(LspFramingError::MissingContentLength)
}

/// JSON-RPC 2.0 request/response identifier (integer or string).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum JsonRpcId {
    Number(i64),
    String(String),
}

impl fmt::Display for JsonRpcId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(n) => write!(f, "{n}"),
            Self::String(s) => f.write_str(s),
        }
    }
}

/// JSON-RPC 2.0 / LSP error object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl JsonRpcError {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL_ERROR: i64 = -32603;
    pub const SERVER_NOT_INITIALIZED: i64 = -32002;
    pub const REQUEST_FAILED: i64 = -32803;
    pub const SERVER_CANCELLED: i64 = -32802;
    pub const CONTENT_MODIFIED: i64 = -32801;
    pub const REQUEST_CANCELLED: i64 = -32800;

    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    pub fn is_cancelled(&self) -> bool {
        self.code == Self::REQUEST_CANCELLED || self.code == Self::SERVER_CANCELLED
    }
}

/// JSON-RPC 2.0 Request (client-to-server or server-to-client).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonRpcRequest {
    pub id: JsonRpcId,
    pub method: String,
    pub params: Option<Value>,
}

/// JSON-RPC 2.0 Response.
///
/// Using `Result<Value, JsonRpcError>` ensures `"result": null` (e.g. LSP `shutdown`) is
/// cleanly distinguished from missing `result`/`error` or error responses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonRpcResponse {
    pub id: JsonRpcId,
    pub payload: Result<Value, JsonRpcError>,
}

impl JsonRpcResponse {
    pub fn ok(id: JsonRpcId, result: Value) -> Self {
        Self {
            id,
            payload: Ok(result),
        }
    }

    pub fn err(id: JsonRpcId, error: JsonRpcError) -> Self {
        Self {
            id,
            payload: Err(error),
        }
    }

    pub fn into_result(self) -> Result<Value, JsonRpcError> {
        self.payload
    }
}

/// JSON-RPC 2.0 Notification (one-way, no `id`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonRpcNotification {
    pub method: String,
    pub params: Option<Value>,
}

/// Tagged union of all JSON-RPC 2.0 messages exchanged over LSP stdio framing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonRpcMessage {
    Request(JsonRpcRequest),
    Response(JsonRpcResponse),
    Notification(JsonRpcNotification),
}

impl JsonRpcMessage {
    pub fn request(id: JsonRpcId, method: impl Into<String>, params: Option<Value>) -> Self {
        Self::Request(JsonRpcRequest {
            id,
            method: method.into(),
            params,
        })
    }

    pub fn notification(method: impl Into<String>, params: Option<Value>) -> Self {
        Self::Notification(JsonRpcNotification {
            method: method.into(),
            params,
        })
    }

    pub fn response_ok(id: JsonRpcId, result: Value) -> Self {
        Self::Response(JsonRpcResponse::ok(id, result))
    }

    pub fn response_err(id: JsonRpcId, error: JsonRpcError) -> Self {
        Self::Response(JsonRpcResponse::err(id, error))
    }

    /// Parses a JSON-RPC 2.0 message from exact UTF-8 JSON bytes (e.g. output of `LspFrameDecoder`).
    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, LspError> {
        let value: Value = serde_json::from_slice(bytes).map_err(|err| LspError::InvalidJson {
            message: err.to_string(),
        })?;
        Self::from_value(value)
    }

    pub fn from_value(value: Value) -> Result<Self, LspError> {
        let mut obj = match value {
            Value::Object(map) => map,
            _ => {
                return Err(LspError::InvalidMessage {
                    message: crate::tr!("core.lsp.rpc_root_must_be_object").to_string(),
                });
            }
        };

        match obj.get("jsonrpc").and_then(Value::as_str) {
            Some("2.0") => {}
            Some(other) => {
                return Err(LspError::InvalidMessage {
                    message: crate::tr!(
                        "core.lsp.rpc_unsupported_version",
                        version = format!("{other:?}")
                    ),
                });
            }
            None => {
                return Err(LspError::InvalidMessage {
                    message: crate::tr!("core.lsp.rpc_missing_version").to_string(),
                });
            }
        }

        if let Some(method_val) = obj.remove("method") {
            let method = match method_val {
                Value::String(s) if !s.is_empty() => s,
                _ => {
                    return Err(LspError::InvalidMessage {
                        message: crate::tr!("core.lsp.rpc_method_non_empty_string").to_string(),
                    });
                }
            };
            let params = obj.remove("params");
            if let Some(id_val) = obj.remove("id") {
                let id = parse_json_rpc_id(id_val)?;
                Ok(Self::Request(JsonRpcRequest { id, method, params }))
            } else {
                Ok(Self::Notification(JsonRpcNotification { method, params }))
            }
        } else {
            let id_val = obj.remove("id").ok_or_else(|| LspError::InvalidMessage {
                message: crate::tr!("core.lsp.rpc_response_missing_id").to_string(),
            })?;
            let id = parse_json_rpc_id(id_val)?;
            let result_entry = obj.remove("result");
            let error_entry = obj.remove("error");

            match (result_entry, error_entry) {
                (None, None) | (None, Some(Value::Null)) => Err(LspError::InvalidMessage {
                    message: crate::tr!("core.lsp.rpc_response_missing_result_or_error")
                        .to_string(),
                }),
                (Some(res_val), None) | (Some(res_val), Some(Value::Null)) => {
                    Ok(Self::Response(JsonRpcResponse::ok(id, res_val)))
                }
                (None, Some(err_val)) | (Some(Value::Null), Some(err_val)) => {
                    let error = parse_json_rpc_error(err_val)?;
                    Ok(Self::Response(JsonRpcResponse::err(id, error)))
                }
                (Some(_), Some(_)) => Err(LspError::InvalidMessage {
                    message: crate::tr!("core.lsp.rpc_response_both_result_and_error").to_string(),
                }),
            }
        }
    }

    pub fn to_value(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("jsonrpc".to_string(), Value::String("2.0".to_string()));
        match self {
            Self::Request(req) => {
                obj.insert("id".to_string(), id_to_value(&req.id));
                obj.insert("method".to_string(), Value::String(req.method.clone()));
                if let Some(params) = &req.params {
                    obj.insert("params".to_string(), params.clone());
                }
            }
            Self::Notification(notif) => {
                obj.insert("method".to_string(), Value::String(notif.method.clone()));
                if let Some(params) = &notif.params {
                    obj.insert("params".to_string(), params.clone());
                }
            }
            Self::Response(resp) => {
                obj.insert("id".to_string(), id_to_value(&resp.id));
                match &resp.payload {
                    Ok(res) => {
                        obj.insert("result".to_string(), res.clone());
                    }
                    Err(err) => {
                        let mut err_obj = Map::new();
                        err_obj.insert("code".to_string(), Value::from(err.code));
                        err_obj.insert("message".to_string(), Value::String(err.message.clone()));
                        if let Some(data) = &err.data {
                            err_obj.insert("data".to_string(), data.clone());
                        }
                        obj.insert("error".to_string(), Value::Object(err_obj));
                    }
                }
            }
        }
        Value::Object(obj)
    }

    /// Serializes this message as compact UTF-8 JSON bytes.
    pub fn to_json_bytes(&self) -> Result<Vec<u8>, LspError> {
        serde_json::to_vec(&self.to_value()).map_err(|err| LspError::InvalidJson {
            message: err.to_string(),
        })
    }

    /// Serializes this message into a complete `Content-Length` LSP frame.
    pub fn to_frame_bytes(&self) -> Result<Vec<u8>, LspError> {
        let json = self.to_json_bytes()?;
        Ok(encode_lsp_frame(&json))
    }
}

fn parse_json_rpc_id(value: Value) -> Result<JsonRpcId, LspError> {
    match value {
        Value::Number(num) => {
            num.as_i64()
                .map(JsonRpcId::Number)
                .ok_or_else(|| LspError::InvalidMessage {
                    message: crate::tr!("core.lsp.rpc_invalid_id", actual = num),
                })
        }
        Value::String(s) => Ok(JsonRpcId::String(s)),
        other => Err(LspError::InvalidMessage {
            message: crate::tr!("core.lsp.rpc_invalid_id", actual = other),
        }),
    }
}

fn id_to_value(id: &JsonRpcId) -> Value {
    match id {
        JsonRpcId::Number(n) => Value::from(*n),
        JsonRpcId::String(s) => Value::String(s.clone()),
    }
}

fn parse_json_rpc_error(value: Value) -> Result<JsonRpcError, LspError> {
    serde_json::from_value(value).map_err(|err| LspError::InvalidMessage {
        message: crate::tr!("core.lsp.rpc_invalid_error_object", err = err),
    })
}

/// Negotiated LSP text document synchronization mode (LSP 3.17 `TextDocumentSyncKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum LspTextDocumentSyncKind {
    None,
    Full,
    #[default]
    Incremental,
}

impl LspTextDocumentSyncKind {
    pub fn from_lsp_u64(value: u64) -> Option<Self> {
        match value {
            0 => Some(Self::None),
            1 => Some(Self::Full),
            2 => Some(Self::Incremental),
            _ => None,
        }
    }
}

/// Negotiated server document synchronization capabilities from `initialize.capabilities.textDocumentSync`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LspTextDocumentSyncCapabilities {
    pub open_close: bool,
    pub change: LspTextDocumentSyncKind,
    pub save: bool,
    pub save_include_text: bool,
}

impl Default for LspTextDocumentSyncCapabilities {
    fn default() -> Self {
        Self {
            open_close: true,
            change: LspTextDocumentSyncKind::Incremental,
            save: true,
            save_include_text: false,
        }
    }
}

/// Summary extracted from the server's `initialize` response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspInitializeSummary {
    pub server_name: Option<String>,
    pub server_version: Option<String>,
    pub position_encoding: LspPositionEncoding,
    pub text_document_sync: LspTextDocumentSyncCapabilities,
    pub features: LspServerFeatureCapabilities,
    pub raw_capabilities: Value,
}

/// Builds LSP 3.17 `initialize` parameters, requesting preferred position encodings
/// (plus clangd's legacy `offsetEncoding` capability for compatibility).
pub fn build_initialize_params(
    workspace_root: &Path,
    client_name: &str,
    client_version: &str,
    preferred_encodings: &[LspPositionEncoding],
) -> Value {
    let encodings: Vec<Value> = if preferred_encodings.is_empty() {
        vec![Value::String(
            LspPositionEncoding::Utf16.as_lsp_str().to_string(),
        )]
    } else {
        preferred_encodings
            .iter()
            .map(|e| Value::String(e.as_lsp_str().to_string()))
            .collect()
    };

    let root_uri = path_to_file_uri(workspace_root);
    let folder_name = workspace_root
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "workspace".to_string());

    serde_json::json!({
        "processId": std::process::id(),
        "clientInfo": {
            "name": client_name,
            "version": client_version,
        },
        "rootUri": root_uri,
        "workspaceFolders": [{
            "uri": root_uri,
            "name": folder_name,
        }],
        "capabilities": {
            "general": {
                "positionEncodings": encodings,
            },
            "offsetEncoding": encodings,
            "window": {
                "workDoneProgress": true,
            },
            "textDocument": {
                "synchronization": {
                    "dynamicRegistration": false,
                    "willSave": false,
                    "willSaveWaitUntil": false,
                    "didSave": true,
                },
                "publishDiagnostics": {
                    "relatedInformation": true,
                    "versionSupport": true,
                    "tagSupport": {
                        "valueSet": [1, 2],
                    },
                },
                "completion": {
                    "dynamicRegistration": false,
                    "completionItem": {
                        "snippetSupport": false,
                        "commitCharactersSupport": false,
                        "documentationFormat": ["markdown", "plaintext"],
                        "deprecatedSupport": true,
                        "preselectSupport": true,
                        "insertReplaceSupport": true,
                    },
                },
                "hover": {
                    "dynamicRegistration": false,
                    "contentFormat": ["markdown", "plaintext"],
                },
                "definition": {
                    "dynamicRegistration": false,
                    "linkSupport": true,
                },
                "references": {
                    "dynamicRegistration": false,
                },
                "callHierarchy": {
                    "dynamicRegistration": false,
                },
                "documentSymbol": {
                    "dynamicRegistration": false,
                    "hierarchicalDocumentSymbolSupport": true,
                },
            },
        },
    })
}

/// Parses server info and negotiated position encoding from an LSP `initialize` result.
pub fn parse_initialize_result(result: &Value) -> LspInitializeSummary {
    let server_name = result
        .get("serverInfo")
        .and_then(|info| info.get("name"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let server_version = result
        .get("serverInfo")
        .and_then(|info| info.get("version"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    let capabilities = result
        .get("capabilities")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));

    // Prefer standard LSP 3.17 `capabilities.positionEncoding`, then clangd's `offsetEncoding`.
    let position_encoding = capabilities
        .get("positionEncoding")
        .and_then(Value::as_str)
        .and_then(LspPositionEncoding::from_lsp_str)
        .or_else(|| {
            result
                .get("offsetEncoding")
                .and_then(Value::as_str)
                .and_then(LspPositionEncoding::from_lsp_str)
        })
        .or_else(|| {
            capabilities
                .get("offsetEncoding")
                .and_then(Value::as_str)
                .and_then(LspPositionEncoding::from_lsp_str)
        })
        .unwrap_or(LspPositionEncoding::Utf16);

    let text_document_sync = parse_text_document_sync_capabilities(&capabilities);
    let features = parse_server_feature_capabilities(&capabilities);

    LspInitializeSummary {
        server_name,
        server_version,
        position_encoding,
        text_document_sync,
        features,
        raw_capabilities: capabilities,
    }
}

/// Parses LSP 3.17 `capabilities.textDocumentSync` (both integer `TextDocumentSyncKind`
/// and object `TextDocumentSyncOptions` forms).
pub fn parse_text_document_sync_capabilities(
    capabilities: &Value,
) -> LspTextDocumentSyncCapabilities {
    let Some(sync) = capabilities.get("textDocumentSync") else {
        return LspTextDocumentSyncCapabilities::default();
    };

    if let Some(kind_num) = sync.as_u64() {
        let change = LspTextDocumentSyncKind::from_lsp_u64(kind_num)
            .unwrap_or(LspTextDocumentSyncKind::Full);
        return LspTextDocumentSyncCapabilities {
            open_close: change != LspTextDocumentSyncKind::None,
            change,
            save: change != LspTextDocumentSyncKind::None,
            save_include_text: false,
        };
    }

    if let Some(obj) = sync.as_object() {
        let open_close = obj
            .get("openClose")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let change = obj
            .get("change")
            .and_then(Value::as_u64)
            .and_then(LspTextDocumentSyncKind::from_lsp_u64)
            .unwrap_or(LspTextDocumentSyncKind::Incremental);
        let (save, save_include_text) = match obj.get("save") {
            Some(Value::Bool(enabled)) => (*enabled, false),
            Some(Value::Object(save_obj)) => (
                true,
                save_obj
                    .get("includeText")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            ),
            _ => (false, false),
        };
        return LspTextDocumentSyncCapabilities {
            open_close,
            change,
            save,
            save_include_text,
        };
    }

    LspTextDocumentSyncCapabilities::default()
}

/// A single bounded `stderr` log line captured from an LSP server process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspStderrLine {
    pub seq: u64,
    pub text: String,
    pub timestamp_ms: u64,
}

/// Bounded ring-style log buffer for LSP `stderr` output.
///
/// Enforces both `max_lines` and `max_bytes`, splits ultra-long lines on valid UTF-8 boundaries,
/// reassembles partial chunks across pipe reads, and tracks dropped lines so truncated logs are
/// never presented as complete.
#[derive(Debug, Clone)]
pub struct LspStderrLogBuffer {
    limits: LogBufferLimits,
    entries: VecDeque<LspStderrLine>,
    total_bytes: usize,
    next_seq: u64,
    dropped_lines: u64,
    pending: String,
}

impl Default for LspStderrLogBuffer {
    fn default() -> Self {
        Self::new(LogBufferLimits::default())
    }
}

impl LspStderrLogBuffer {
    pub fn new(limits: LogBufferLimits) -> Self {
        Self {
            limits: LogBufferLimits {
                max_lines: limits.max_lines.max(1),
                max_bytes: limits.max_bytes.max(64),
                max_chars_per_line: limits.max_chars_per_line.max(16),
            },
            entries: VecDeque::new(),
            total_bytes: 0,
            next_seq: 1,
            dropped_lines: 0,
            pending: String::new(),
        }
    }

    pub fn entries(&self) -> &VecDeque<LspStderrLine> {
        &self.entries
    }

    pub fn dropped_lines(&self) -> u64 {
        self.dropped_lines
    }

    pub fn has_gaps(&self) -> bool {
        self.dropped_lines > 0
    }

    pub fn push_chunk(&mut self, chunk: &str, timestamp_ms: u64) {
        if chunk.is_empty() {
            return;
        }
        self.pending.push_str(chunk);

        while let Some(newline_pos) = self.pending.find('\n') {
            let mut line = self.pending[..newline_pos].to_string();
            if line.ends_with('\r') {
                line.pop();
            }
            self.pending.drain(..=newline_pos);
            self.push_segmented_line(&line, timestamp_ms);
        }

        // Guard against unbounded memory if a process prints megabytes without any newline.
        let max_pending_bytes = self.limits.max_chars_per_line.saturating_mul(4);
        if self.pending.len() > max_pending_bytes {
            let drained = std::mem::take(&mut self.pending);
            self.push_segmented_line(&drained, timestamp_ms);
        }
    }

    pub fn flush_pending(&mut self, timestamp_ms: u64) {
        if !self.pending.is_empty() {
            let mut drained = std::mem::take(&mut self.pending);
            if drained.ends_with('\r') {
                drained.pop();
            }
            self.push_segmented_line(&drained, timestamp_ms);
        }
    }

    fn push_segmented_line(&mut self, line: &str, timestamp_ms: u64) {
        if line.is_empty() {
            self.push_entry(String::new(), timestamp_ms);
            return;
        }
        let max_chars = self.limits.max_chars_per_line;
        let mut start_byte = 0;
        let mut char_count = 0;
        for (byte_idx, _) in line.char_indices() {
            if char_count == max_chars {
                self.push_entry(line[start_byte..byte_idx].to_string(), timestamp_ms);
                start_byte = byte_idx;
                char_count = 0;
            }
            char_count += 1;
        }
        if start_byte < line.len() {
            self.push_entry(line[start_byte..].to_string(), timestamp_ms);
        }
    }

    fn push_entry(&mut self, text: String, timestamp_ms: u64) {
        let entry_bytes = text.len().max(1);
        let seq = self.next_seq;
        self.next_seq += 1;

        self.entries.push_back(LspStderrLine {
            seq,
            text,
            timestamp_ms,
        });
        self.total_bytes += entry_bytes;

        while self.entries.len() > self.limits.max_lines
            || (self.total_bytes > self.limits.max_bytes && self.entries.len() > 1)
        {
            if let Some(evicted) = self.entries.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.text.len().max(1));
                self.dropped_lines += 1;
            }
        }
    }
}

/// Low-level launch configuration for any stdio LSP process (spawned directly via argv, no shell).
#[derive(Debug, Clone)]
pub struct LspProcessConfig {
    pub executable: OsString,
    pub args: Vec<OsString>,
    pub working_directory: PathBuf,
    pub environment_overrides: BTreeMap<OsString, OsString>,
    pub startup_timeout: Duration,
    pub request_timeout: Duration,
    pub shutdown_timeout: Duration,
    pub kill_grace_period: Duration,
    pub framing_limits: LspFramingLimits,
    pub stderr_limits: LogBufferLimits,
}

impl LspProcessConfig {
    pub fn new(executable: impl Into<OsString>, working_directory: impl Into<PathBuf>) -> Self {
        Self {
            executable: executable.into(),
            args: Vec::new(),
            working_directory: working_directory.into(),
            environment_overrides: BTreeMap::new(),
            startup_timeout: Duration::from_secs(DEFAULT_LSP_STARTUP_TIMEOUT_SECS),
            request_timeout: Duration::from_secs(DEFAULT_LSP_REQUEST_TIMEOUT_SECS),
            shutdown_timeout: Duration::from_secs(DEFAULT_LSP_SHUTDOWN_TIMEOUT_SECS),
            kill_grace_period: Duration::from_millis(DEFAULT_LSP_KILL_GRACE_MS),
            framing_limits: LspFramingLimits::default(),
            stderr_limits: LogBufferLimits::default(),
        }
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    pub fn framing_limits(mut self, limits: LspFramingLimits) -> Self {
        self.framing_limits = limits;
        self
    }

    pub fn stderr_limits(mut self, limits: LogBufferLimits) -> Self {
        self.stderr_limits = limits;
        self
    }
}

/// Validated `clangd` launch configuration enforcing Pinara Section 6.2 safety rules:
/// - Binds to a single explicit build directory (`--compile-commands-dir=<dir>`);
/// - Restricts `--query-driver` to confirmed absolute compiler paths (never disk-wide `*`);
/// - Does not inject external compiler builtin header flags by default.
#[derive(Debug, Clone)]
pub struct ClangdLaunchConfig {
    pub executable: PathBuf,
    pub working_directory: PathBuf,
    pub compile_commands_dir: Option<PathBuf>,
    pub query_drivers: Vec<PathBuf>,
    pub background_index: bool,
    pub clang_tidy: bool,
    pub header_insertion_never: bool,
    pub extra_args: Vec<OsString>,
    pub environment_overrides: BTreeMap<OsString, OsString>,
    pub startup_timeout: Duration,
    pub request_timeout: Duration,
    pub shutdown_timeout: Duration,
    pub kill_grace_period: Duration,
    pub framing_limits: LspFramingLimits,
    pub stderr_limits: LogBufferLimits,
}

impl ClangdLaunchConfig {
    pub fn new(executable: impl Into<PathBuf>, working_directory: impl Into<PathBuf>) -> Self {
        Self {
            executable: executable.into(),
            working_directory: working_directory.into(),
            compile_commands_dir: None,
            query_drivers: Vec::new(),
            background_index: true,
            clang_tidy: false,
            header_insertion_never: true,
            extra_args: Vec::new(),
            environment_overrides: BTreeMap::new(),
            startup_timeout: Duration::from_secs(DEFAULT_LSP_STARTUP_TIMEOUT_SECS),
            request_timeout: Duration::from_secs(DEFAULT_LSP_REQUEST_TIMEOUT_SECS),
            shutdown_timeout: Duration::from_secs(DEFAULT_LSP_SHUTDOWN_TIMEOUT_SECS),
            kill_grace_period: Duration::from_millis(DEFAULT_LSP_KILL_GRACE_MS),
            framing_limits: LspFramingLimits::default(),
            stderr_limits: LogBufferLimits::default(),
        }
    }

    /// Validates safety constraints and converts into an argv `LspProcessConfig`.
    pub fn into_process_config(self) -> Result<LspProcessConfig, LspError> {
        let mut args: Vec<OsString> = Vec::new();

        if let Some(dir) = &self.compile_commands_dir {
            let clean = strip_windows_verbatim_prefix(dir);
            let mut arg = OsString::from("--compile-commands-dir=");
            arg.push(clean.as_os_str());
            args.push(arg);
        }

        if !self.query_drivers.is_empty() {
            let mut validated = Vec::with_capacity(self.query_drivers.len());
            for driver in &self.query_drivers {
                validated.push(validate_query_driver_path(driver)?);
            }
            args.push(OsString::from(format!(
                "--query-driver={}",
                validated.join(",")
            )));
        }

        if self.background_index {
            args.push(OsString::from("--background-index"));
        } else {
            args.push(OsString::from("--background-index=false"));
        }

        if !self.clang_tidy {
            args.push(OsString::from("--clang-tidy=false"));
        }

        if self.header_insertion_never {
            args.push(OsString::from("--header-insertion=never"));
        }

        for extra in &self.extra_args {
            let lossy = extra.to_string_lossy();
            if lossy.starts_with("--query-driver") {
                return Err(LspError::InvalidConfig {
                    message: crate::tr!("core.lsp.config_extra_args_query_driver_forbidden")
                        .to_string(),
                });
            }
            args.push(extra.clone());
        }

        Ok(LspProcessConfig {
            executable: strip_windows_verbatim_prefix(&self.executable).into_os_string(),
            args,
            working_directory: strip_windows_verbatim_prefix(&self.working_directory),
            environment_overrides: self.environment_overrides,
            startup_timeout: self.startup_timeout,
            request_timeout: self.request_timeout,
            shutdown_timeout: self.shutdown_timeout,
            kill_grace_period: self.kill_grace_period,
            framing_limits: self.framing_limits,
            stderr_limits: self.stderr_limits,
        })
    }
}

/// Validates a confirmed compiler path for `clangd --query-driver`.
///
/// Rejects relative paths, wildcard globs (`*`, `?`), and commas so Pinara never passes a
/// disk-wide `--query-driver=*` pattern.
pub fn validate_query_driver_path(path: &Path) -> Result<String, LspError> {
    let clean = strip_windows_verbatim_prefix(path);
    let raw = clean.to_string_lossy();
    if raw.trim().is_empty() {
        return Err(LspError::InvalidConfig {
            message: crate::tr!("core.lsp.config_query_driver_empty").to_string(),
        });
    }
    if raw.contains('*') || raw.contains('?') {
        return Err(LspError::InvalidConfig {
            message: crate::tr!("core.lsp.config_query_driver_wildcard", raw = raw),
        });
    }
    if raw.contains(',') {
        return Err(LspError::InvalidConfig {
            message: crate::tr!("core.lsp.config_query_driver_comma", raw = raw),
        });
    }
    let is_abs = clean.is_absolute() || is_windows_drive_absolute(&raw);
    if !is_abs {
        return Err(LspError::InvalidConfig {
            message: crate::tr!("core.lsp.config_query_driver_must_be_absolute", raw = raw),
        });
    }
    // Red Line #4: Never allow Keil AC5 `armcc` / `armcc.exe` into `clangd --query-driver`.
    if let Some(file_name) = clean.file_name().and_then(|n| n.to_str()) {
        let lower_name = file_name.to_ascii_lowercase();
        if lower_name == "armcc" || lower_name == "armcc.exe" {
            return Err(LspError::InvalidConfig {
                message: crate::tr!("core.lsp.config_query_driver_armcc_forbidden", raw = raw),
            });
        }
    }
    Ok(raw.replace('\\', "/"))
}

fn is_windows_drive_absolute(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

/// Converts a filesystem path (including Windows drive paths, spaces, and UTF-8 CJK characters)
/// into a `file://` URI suitable for LSP `rootUri` and `TextDocumentIdentifier.uri`.
pub fn path_to_file_uri(path: &Path) -> String {
    let clean = strip_windows_verbatim_prefix(path);
    let raw = clean.to_string_lossy().replace('\\', "/");

    let mut uri = String::from("file://");
    if is_windows_drive_absolute(&raw) {
        uri.push('/');
        // Preserve Windows drive designator (`C:`) verbatim per RFC 8089 / clangd convention.
        let mut chars = raw.chars();
        if let Some(drive) = chars.next() {
            uri.push(drive);
        }
        if let Some(colon) = chars.next() {
            uri.push(colon);
        }
        percent_encode_uri_path(chars.as_str(), &mut uri);
    } else if let Some(unc) = raw.strip_prefix("//") {
        // UNC path `//server/share/...` -> `file://server/share/...`
        percent_encode_uri_path(unc, &mut uri);
    } else {
        if !raw.starts_with('/') {
            uri.push('/');
        }
        percent_encode_uri_path(&raw, &mut uri);
    }
    uri
}

/// Converts a `file://` URI back into a `PathBuf` (handling Windows `file:///C:/...` and percent escapes).
pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let decoded = percent_decode_utf8(rest)?;

    if let Some(without_slash) = decoded.strip_prefix('/')
        && is_windows_drive_absolute(without_slash)
    {
        #[cfg(windows)]
        {
            return Some(PathBuf::from(without_slash.replace('/', "\\")));
        }
        #[cfg(not(windows))]
        {
            return Some(PathBuf::from(without_slash));
        }
    }

    if decoded.starts_with('/') {
        Some(PathBuf::from(decoded))
    } else {
        // UNC authority: `file://server/share/...`
        #[cfg(windows)]
        {
            Some(PathBuf::from(format!("\\\\{}", decoded.replace('/', "\\"))))
        }
        #[cfg(not(windows))]
        {
            Some(PathBuf::from(format!("//{decoded}")))
        }
    }
}

fn percent_encode_uri_path(path: &str, out: &mut String) {
    for &b in path.as_bytes() {
        let is_unreserved =
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/');
        if is_unreserved {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(hex_upper(b >> 4));
            out.push(hex_upper(b & 0x0F));
        }
    }
}

fn hex_upper(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        10..=15 => (b'A' + (nibble - 10)) as char,
        _ => '0',
    }
}

fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = from_hex_digit(bytes[i + 1])?;
            let lo = from_hex_digit(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn from_hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing_uses_utf8_byte_length_not_char_count() {
        let msg = JsonRpcMessage::notification(
            "window/logMessage",
            Some(serde_json::json!({
                "message": "芯片状态：正常 🚀 LED_GPIO"
            })),
        );
        let json_bytes = msg.to_json_bytes().expect("serialize");
        let json_str = std::str::from_utf8(&json_bytes).expect("utf8");
        assert!(
            json_bytes.len() > json_str.chars().count(),
            "test fixture must contain multi-byte UTF-8 characters"
        );

        let frame = msg.to_frame_bytes().expect("frame");
        let expected_prefix = format!("Content-Length: {}\r\n\r\n", json_bytes.len());
        assert!(frame.starts_with(expected_prefix.as_bytes()));

        let mut decoder = LspFrameDecoder::default();
        decoder.push(&frame);
        let decoded_bytes = decoder.next_frame().unwrap().expect("one frame");
        assert_eq!(decoded_bytes, json_bytes);
        assert!(decoder.next_frame().unwrap().is_none());
        assert!(decoder.finish_eof().is_ok());

        let parsed = JsonRpcMessage::from_json_bytes(&decoded_bytes).unwrap();
        assert_eq!(parsed, msg);
    }

    #[test]
    fn decoder_reassembles_one_byte_chunks_and_multiple_coalesced_frames() {
        let msg1 = JsonRpcMessage::request(
            JsonRpcId::Number(1),
            "initialize",
            Some(serde_json::json!({"note": "中文初始化"})),
        );
        let msg2 = JsonRpcMessage::notification("initialized", Some(serde_json::json!({})));
        let msg3 = JsonRpcMessage::response_ok(JsonRpcId::Number(2), Value::Null);
        let msg4 = JsonRpcMessage::response_err(
            JsonRpcId::String("req-4".to_string()),
            JsonRpcError::new(JsonRpcError::REQUEST_CANCELLED, "已取消"),
        );

        // Include optional Content-Type header + case-insensitive Content-Length on msg2.
        let mut combined = msg1.to_frame_bytes().unwrap();
        let m2_json = msg2.to_json_bytes().unwrap();
        combined.extend_from_slice(
            format!(
                "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\ncontent-length: {}\r\n\r\n",
                m2_json.len()
            )
            .as_bytes(),
        );
        combined.extend_from_slice(&m2_json);
        combined.extend_from_slice(&msg3.to_frame_bytes().unwrap());
        combined.extend_from_slice(&msg4.to_frame_bytes().unwrap());

        // 1) Feed 1 byte at a time (splits headers, \r\n\r\n, and multi-byte UTF-8 chars).
        let mut byte_decoder = LspFrameDecoder::default();
        let mut byte_decoded = Vec::new();
        for &b in &combined {
            byte_decoder.push(&[b]);
            while let Some(frame) = byte_decoder.next_frame().unwrap() {
                byte_decoded.push(JsonRpcMessage::from_json_bytes(&frame).unwrap());
            }
        }
        assert!(byte_decoder.finish_eof().is_ok());
        assert_eq!(
            byte_decoded,
            vec![msg1.clone(), msg2.clone(), msg3.clone(), msg4.clone()]
        );

        // 2) Feed all 4 messages in a single coalesced chunk.
        let mut bulk_decoder = LspFrameDecoder::default();
        bulk_decoder.push(&combined);
        let mut bulk_decoded = Vec::new();
        while let Some(frame) = bulk_decoder.next_frame().unwrap() {
            bulk_decoded.push(JsonRpcMessage::from_json_bytes(&frame).unwrap());
        }
        assert!(bulk_decoder.finish_eof().is_ok());
        assert_eq!(bulk_decoded, vec![msg1, msg2, msg3, msg4]);
    }

    #[test]
    fn decoder_rejects_malformed_headers_limits_and_truncated_eof() {
        // Missing Content-Length
        let mut dec = LspFrameDecoder::default();
        dec.push(b"Content-Type: application/vscode-jsonrpc; charset=utf-8\r\n\r\n");
        assert_eq!(dec.next_frame(), Err(LspFramingError::MissingContentLength));

        // Duplicate Content-Length
        let mut dec = LspFrameDecoder::default();
        dec.push(b"Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}");
        assert_eq!(
            dec.next_frame(),
            Err(LspFramingError::DuplicateContentLength {
                first: 2,
                second: 2
            })
        );

        // Invalid numeric value (negative / non-digits)
        let mut dec = LspFrameDecoder::default();
        dec.push(b"Content-Length: -5\r\n\r\n");
        assert_eq!(
            dec.next_frame(),
            Err(LspFramingError::InvalidContentLength {
                raw: "-5".to_string()
            })
        );

        // Garbage stdout without colon
        let mut dec = LspFrameDecoder::default();
        dec.push(b"clangd: unexpected stdout banner\r\nnot a header\r\n\r\n");
        assert!(matches!(
            dec.next_frame(),
            Err(LspFramingError::MalformedHeaderLine { .. })
        ));

        // Header exceeds limit even before \r\n\r\n arrives
        let mut dec = LspFrameDecoder::new(LspFramingLimits {
            max_header_bytes: 32,
            max_message_bytes: 1024,
        });
        dec.push(&[b'X'; 40]);
        assert_eq!(
            dec.next_frame(),
            Err(LspFramingError::HeaderTooLarge { limit: 32 })
        );

        // Body exceeds max_message_bytes
        let mut dec = LspFrameDecoder::new(LspFramingLimits {
            max_header_bytes: 256,
            max_message_bytes: 16,
        });
        dec.push(b"Content-Length: 32\r\n\r\n");
        assert_eq!(
            dec.next_frame(),
            Err(LspFramingError::MessageTooLarge {
                content_length: 32,
                limit: 16
            })
        );

        // Truncated EOF in body
        let mut dec = LspFrameDecoder::default();
        dec.push(b"Content-Length: 10\r\n\r\n12345");
        assert_eq!(dec.next_frame(), Ok(None));
        assert_eq!(
            dec.finish_eof(),
            Err(LspFramingError::UnexpectedEofInBody {
                expected: 10,
                received: 5
            })
        );

        // Truncated EOF in header
        let mut dec = LspFrameDecoder::default();
        dec.push(b"Content-Length: 10\r\n");
        assert_eq!(dec.next_frame(), Ok(None));
        assert_eq!(
            dec.finish_eof(),
            Err(LspFramingError::UnexpectedEofInHeader { buffered_bytes: 20 })
        );
    }

    #[test]
    fn json_rpc_codec_handles_shutdown_null_result_and_rejects_invalid_envelopes() {
        // LSP shutdown response has `"result": null`
        let shutdown_raw = br#"{"jsonrpc":"2.0","id":7,"result":null}"#;
        let parsed = JsonRpcMessage::from_json_bytes(shutdown_raw).unwrap();
        assert_eq!(
            parsed,
            JsonRpcMessage::response_ok(JsonRpcId::Number(7), Value::Null)
        );
        let roundtrip = JsonRpcMessage::from_json_bytes(&parsed.to_json_bytes().unwrap()).unwrap();
        assert_eq!(roundtrip, parsed);

        // Missing result and error
        let missing = br#"{"jsonrpc":"2.0","id":7}"#;
        assert!(matches!(
            JsonRpcMessage::from_json_bytes(missing),
            Err(LspError::InvalidMessage { .. })
        ));

        // Wrong jsonrpc version
        let bad_ver = br#"{"jsonrpc":"1.0","method":"exit"}"#;
        assert!(matches!(
            JsonRpcMessage::from_json_bytes(bad_ver),
            Err(LspError::InvalidMessage { .. })
        ));
    }

    #[test]
    fn clangd_launch_config_enforces_restricted_query_driver_and_no_builtin_header_override() {
        let mut cfg = ClangdLaunchConfig::new(
            r"C:\Program Files\LLVM\bin\clangd.exe",
            r"E:\code\Pinara\fixtures\projects\stm32_minimal_c",
        );
        cfg.compile_commands_dir = Some(PathBuf::from(
            r"\\?\E:\code\Pinara\fixtures\projects\stm32_minimal_c\build\Debug",
        ));
        cfg.query_drivers = vec![PathBuf::from(
            r"E:\Toolchains\Arm GNU Toolchain arm-none-eabi\bin\arm-none-eabi-gcc.exe",
        )];

        let proc_cfg = cfg.into_process_config().expect("valid clangd config");
        let args: Vec<String> = proc_cfg
            .args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|a| {
            a == r"--compile-commands-dir=E:\code\Pinara\fixtures\projects\stm32_minimal_c\build\Debug"
        }));
        assert!(args.iter().any(|a| {
            a == "--query-driver=E:/Toolchains/Arm GNU Toolchain arm-none-eabi/bin/arm-none-eabi-gcc.exe"
        }));
        assert!(args.iter().any(|a| a == "--background-index"));
        assert!(args.iter().any(|a| a == "--clang-tidy=false"));
        assert!(args.iter().any(|a| a == "--header-insertion=never"));

        // Reject wildcard-all query-driver
        let mut wildcard_cfg = ClangdLaunchConfig::new("clangd.exe", r"E:\proj");
        wildcard_cfg.query_drivers = vec![PathBuf::from("*")];
        assert!(matches!(
            wildcard_cfg.into_process_config(),
            Err(LspError::InvalidConfig { .. })
        ));

        // Reject relative query-driver
        let mut rel_cfg = ClangdLaunchConfig::new("clangd.exe", r"E:\proj");
        rel_cfg.query_drivers = vec![PathBuf::from("arm-none-eabi-gcc.exe")];
        assert!(matches!(
            rel_cfg.into_process_config(),
            Err(LspError::InvalidConfig { .. })
        ));

        // Reject smuggling --query-driver=* through extra_args
        let mut bypass_cfg = ClangdLaunchConfig::new("clangd.exe", r"E:\proj");
        bypass_cfg.extra_args = vec![OsString::from("--query-driver=*")];
        assert!(matches!(
            bypass_cfg.into_process_config(),
            Err(LspError::InvalidConfig { .. })
        ));
    }

    #[test]
    fn initialize_result_negotiates_position_encoding_and_file_uri_roundtrips_chinese_spaces() {
        let root = Path::new(r"\\?\E:\code\STM32 工程\中文目录");
        let uri = path_to_file_uri(root);
        assert!(uri.starts_with("file:///E:/code/STM32%20"));
        let decoded = file_uri_to_path(&uri).expect("decode uri");
        assert_eq!(
            decoded.to_string_lossy().replace('\\', "/"),
            "E:/code/STM32 工程/中文目录"
        );

        let params = build_initialize_params(
            root,
            "Pinara",
            "0.1.0-alpha.0",
            &[LspPositionEncoding::Utf8, LspPositionEncoding::Utf16],
        );
        assert_eq!(params["rootUri"], Value::String(uri));

        // Standard LSP 3.17 positionEncoding
        let summary_utf8 = parse_initialize_result(&serde_json::json!({
            "serverInfo": { "name": "clangd", "version": "19.1.0" },
            "capabilities": { "positionEncoding": "utf-8" }
        }));
        assert_eq!(summary_utf8.server_name.as_deref(), Some("clangd"));
        assert_eq!(summary_utf8.position_encoding, LspPositionEncoding::Utf8);

        // Legacy clangd offsetEncoding fallback
        let summary_legacy = parse_initialize_result(&serde_json::json!({
            "capabilities": { "offsetEncoding": "utf-8" }
        }));
        assert_eq!(summary_legacy.position_encoding, LspPositionEncoding::Utf8);

        // Spec default when omitted is UTF-16
        let summary_default = parse_initialize_result(&serde_json::json!({
            "capabilities": {}
        }));
        assert_eq!(
            summary_default.position_encoding,
            LspPositionEncoding::Utf16
        );
    }

    #[test]
    fn stderr_log_buffer_enforces_limits_reassembles_chunks_and_tracks_gaps() {
        let mut buf = LspStderrLogBuffer::new(LogBufferLimits {
            max_lines: 3,
            max_bytes: 256,
            max_chars_per_line: 16,
        });
        buf.push_chunk("第一行日志", 10);
        buf.push_chunk("续写\r\n第二行\n第三行\n第四行\n", 20);
        buf.push_chunk("尾行无换行", 30);
        buf.flush_pending(30);

        assert!(buf.has_gaps());
        assert_eq!(buf.dropped_lines(), 2);
        let texts: Vec<&str> = buf.entries().iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, vec!["第三行", "第四行", "尾行无换行"]);
    }
}
