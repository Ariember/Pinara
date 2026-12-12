use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pinara_core::{
    JsonRpcError, JsonRpcId, JsonRpcMessage, JsonRpcNotification, JsonRpcRequest, LspError,
    LspInitializeSummary, LspLifecycleStatus, LspPositionEncoding, LspProcessConfig, LspSessionId,
    LspStderrLine, LspStderrLogBuffer, ProcessExitStatus, WorkspaceEpoch, WorkspaceId,
    build_initialize_params, parse_initialize_result,
};
use serde_json::Value;
use tokio::io::AsyncReadExt as _;
use tokio::sync::{mpsc, oneshot, watch};

use crate::lsp::process::{LspProcessHandle, spawn_lsp_process};
use crate::lsp::transport::{LspFrameReader, LspFrameWriter};
#[cfg(windows)]
use crate::platform::windows::WindowsJobGroup;
use crate::process::CancelToken;

const WRITER_QUEUE_CAPACITY: usize = 256;
const EVENT_QUEUE_CAPACITY: usize = 1024;

/// Typed events emitted asynchronously by an `LspClient` session to higher layers / UI.
#[derive(Debug, Clone)]
pub enum LspServerEvent {
    LifecycleChanged {
        session_id: LspSessionId,
        workspace_id: WorkspaceId,
        workspace_epoch: WorkspaceEpoch,
        status: LspLifecycleStatus,
    },
    Notification {
        session_id: LspSessionId,
        workspace_id: WorkspaceId,
        workspace_epoch: WorkspaceEpoch,
        notification: JsonRpcNotification,
    },
    ServerRequest {
        session_id: LspSessionId,
        workspace_id: WorkspaceId,
        workspace_epoch: WorkspaceEpoch,
        request: JsonRpcRequest,
    },
    StderrChunk {
        session_id: LspSessionId,
        workspace_id: WorkspaceId,
        workspace_epoch: WorkspaceEpoch,
        text: String,
    },
    ProtocolError {
        session_id: LspSessionId,
        workspace_id: WorkspaceId,
        workspace_epoch: WorkspaceEpoch,
        error: LspError,
    },
    Exited {
        session_id: LspSessionId,
        workspace_id: WorkspaceId,
        workspace_epoch: WorkspaceEpoch,
        status: ProcessExitStatus,
        job_cleanup_error: Option<String>,
    },
}

/// Final outcome returned by `LspClient::shutdown` or `LspClient::terminate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspExitOutcome {
    pub status: ProcessExitStatus,
    pub shutdown_rpc_error: Option<String>,
    pub job_cleanup_error: Option<String>,
}

/// Handle for an already-enqueued JSON-RPC 2.0 request on `LspClient`'s FIFO stdin queue.
///
/// Separating enqueue (`LspClient::start_request`) from awaiting (`LspPendingRequest::wait`)
/// guarantees strict wire ordering between `didChange` notifications and subsequent requests
/// even when multiple requests remain in flight concurrently.
pub struct LspPendingRequest {
    id: JsonRpcId,
    method: String,
    resp_rx: Option<oneshot::Receiver<Result<Value, LspError>>>,
    timeout: Duration,
    deadline: tokio::time::Instant,
    cancel: Option<CancelToken>,
    shared: Arc<SharedLspState>,
    writer_tx: mpsc::Sender<WriterCommand>,
    completed: bool,
}

impl LspPendingRequest {
    pub fn id(&self) -> &JsonRpcId {
        &self.id
    }

    pub fn method(&self) -> &str {
        &self.method
    }

    /// Awaits the response using the deadline established before enqueueing.
    pub async fn wait(mut self) -> Result<Value, LspError> {
        let Some(resp_rx) = self.resp_rx.take() else {
            self.completed = true;
            return Err(LspError::ServerExited {
                detail: pinara_core::tr!("engine.lsp.response_channel_closed").to_string(),
            });
        };

        let result = tokio::select! {
            biased;
            () = wait_for_cancel(self.cancel.as_ref()) => {
                Err(LspError::Cancelled { method: self.method.clone() })
            }
            () = tokio::time::sleep_until(self.deadline) => {
                Err(LspError::Timeout {
                    method: self.method.clone(),
                    timeout_ms: self.timeout.as_millis() as u64,
                })
            }
            res = resp_rx => res.unwrap_or_else(|_| Err(LspError::ServerExited {
                detail: pinara_core::tr!("engine.lsp.response_channel_closed").to_string(),
            })),
        };

        cancel_pending_request_inner(&self.shared, &self.writer_tx, &self.id);
        self.completed = true;
        result
    }
}

impl Drop for LspPendingRequest {
    fn drop(&mut self) {
        if !self.completed {
            cancel_pending_request_inner(&self.shared, &self.writer_tx, &self.id);
        }
    }
}

enum WriterCommand {
    Send(JsonRpcMessage),
    CloseStdin,
}

#[derive(Default)]
struct PendingRequestsState {
    closed: bool,
    close_error: Option<LspError>,
    map: HashMap<JsonRpcId, oneshot::Sender<Result<Value, LspError>>>,
}

impl PendingRequestsState {
    fn fail_all(&mut self, error: LspError) {
        if !self.closed {
            self.closed = true;
            self.close_error = Some(error.clone());
        }
        let reason = self.close_error.clone().unwrap_or(error);
        for (_, waiter) in self.map.drain() {
            let _ = waiter.send(Err(reason.clone()));
        }
    }
}

struct SharedLspState {
    session_id: LspSessionId,
    workspace_id: WorkspaceId,
    workspace_epoch: WorkspaceEpoch,
    pid: Option<u32>,
    next_request_id: AtomicI64,
    shutting_down: AtomicBool,
    exited: AtomicBool,
    status: Mutex<LspLifecycleStatus>,
    pending: Mutex<PendingRequestsState>,
    stderr_log: Mutex<LspStderrLogBuffer>,
    startup_timeout: Duration,
    request_timeout: Duration,
    shutdown_timeout: Duration,
    kill_grace_period: Duration,
    force_kill: CancelToken,
    exit_watch_rx: watch::Receiver<Option<(ProcessExitStatus, Option<String>)>>,
    // Only background event producers keep the channel open after process exit.
    event_tx: mpsc::WeakSender<LspServerEvent>,
}

impl SharedLspState {
    fn transport_error(&self) -> LspError {
        self.pending
            .lock()
            .expect("pending mutex")
            .close_error
            .clone()
            .unwrap_or_else(|| LspError::TransportClosed {
                detail: pinara_core::tr!("engine.lsp.stdin_channel_closed").to_string(),
            })
    }

    fn fail_transport(&self, error: LspError) {
        self.pending
            .lock()
            .expect("pending mutex")
            .fail_all(error.clone());
        if !self.shutting_down.load(Ordering::SeqCst) {
            self.set_status(LspLifecycleStatus::Failed {
                reason: error.to_string(),
            });
        }
        self.force_kill.cancel();
    }

    fn set_status(&self, new_status: LspLifecycleStatus) {
        {
            let mut guard = self.status.lock().expect("status mutex");
            if *guard == new_status {
                return;
            }
            *guard = new_status.clone();
        }
        if let Some(event_tx) = self.event_tx.upgrade() {
            let _ = event_tx.try_send(LspServerEvent::LifecycleChanged {
                session_id: self.session_id,
                workspace_id: self.workspace_id,
                workspace_epoch: self.workspace_epoch,
                status: new_status,
            });
        }
    }

    fn status(&self) -> LspLifecycleStatus {
        self.status.lock().expect("status mutex").clone()
    }
}

// Abandoning a document notification can invalidate the synchronizer's advanced version.
struct LspSendGuard<'a> {
    shared: &'a SharedLspState,
    completed: bool,
}

impl Drop for LspSendGuard<'_> {
    fn drop(&mut self) {
        if !self.completed {
            self.shared.fail_transport(self.shared.transport_error());
        }
    }
}

/// Owned only by `LspClient` handles (never by background tasks) so dropping the last
/// `LspClient` deterministically terminates the Windows Job Object process tree and stops
/// background I/O tasks.
struct LspSessionGuard {
    shared: Arc<SharedLspState>,
    #[cfg(windows)]
    job_group: Arc<WindowsJobGroup>,
}

impl Drop for LspSessionGuard {
    fn drop(&mut self) {
        if !self.shared.exited.load(Ordering::SeqCst) {
            self.shared.shutting_down.store(true, Ordering::SeqCst);
            #[cfg(windows)]
            {
                let _ = self.job_group.terminate();
            }
            self.shared.force_kill.cancel();
        }
    }
}

/// Bidirectional, async JSON-RPC 2.0 / LSP client managing a single language server process.
///
/// - `stdout` is dedicated to byte-exact LSP framing;
/// - `stderr` is drained concurrently into a bounded log buffer;
/// - Outgoing requests/notifications preserve strict FIFO ordering;
/// - In-flight requests support per-request cancellation (`$/cancelRequest`), timeouts,
///   stale/late response suppression, and immediate failure if the server crashes;
/// - Dropping the last clone cleans up the entire Windows Job Object process tree.
#[derive(Clone)]
pub struct LspClient {
    shared: Arc<SharedLspState>,
    writer_tx: mpsc::Sender<WriterCommand>,
    _guard: Arc<LspSessionGuard>,
}

impl LspClient {
    /// Spawns the configured LSP server process and starts background stdio / exit tasks.
    pub fn spawn(
        session_id: LspSessionId,
        workspace_id: WorkspaceId,
        workspace_epoch: WorkspaceEpoch,
        config: LspProcessConfig,
    ) -> Result<(Self, mpsc::Receiver<LspServerEvent>), LspError> {
        let (pipes, process_handle) = spawn_lsp_process(&config)?;
        let pid = process_handle.pid();
        #[cfg(windows)]
        let job_group = process_handle.job_group();

        let (event_tx, event_rx) = mpsc::channel(EVENT_QUEUE_CAPACITY);
        let (writer_tx, writer_rx) = mpsc::channel(WRITER_QUEUE_CAPACITY);
        let (exit_watch_tx, exit_watch_rx) = watch::channel(None);

        let shared = Arc::new(SharedLspState {
            session_id,
            workspace_id,
            workspace_epoch,
            pid,
            next_request_id: AtomicI64::new(1),
            shutting_down: AtomicBool::new(false),
            exited: AtomicBool::new(false),
            status: Mutex::new(LspLifecycleStatus::Starting),
            pending: Mutex::new(PendingRequestsState::default()),
            stderr_log: Mutex::new(LspStderrLogBuffer::new(config.stderr_limits)),
            startup_timeout: config.startup_timeout,
            request_timeout: config.request_timeout,
            shutdown_timeout: config.shutdown_timeout,
            kill_grace_period: config.kill_grace_period,
            force_kill: CancelToken::new(),
            exit_watch_rx,
            event_tx: event_tx.downgrade(),
        });

        let _ = event_tx.try_send(LspServerEvent::LifecycleChanged {
            session_id,
            workspace_id,
            workspace_epoch,
            status: LspLifecycleStatus::Starting,
        });

        let started = Instant::now();

        // 1) Ordered stdin writer task
        let writer_shared = Arc::clone(&shared);
        tokio::spawn(run_writer_task(pipes.stdin, writer_rx, writer_shared));

        // 2) Framed stdout reader task
        let stdout_shared = Arc::clone(&shared);
        tokio::spawn(run_stdout_reader_task(
            pipes.stdout,
            config.framing_limits,
            stdout_shared,
            event_tx.clone(),
        ));

        // 3) Concurrent bounded stderr drainer task
        let stderr_shared = Arc::clone(&shared);
        tokio::spawn(run_stderr_reader_task(
            pipes.stderr,
            started,
            stderr_shared,
            event_tx.clone(),
        ));

        // 4) Process exit / Windows Job Object termination monitor
        let monitor_shared = Arc::clone(&shared);
        tokio::spawn(run_process_monitor_task(
            process_handle,
            exit_watch_tx,
            monitor_shared,
            event_tx,
        ));

        let guard = Arc::new(LspSessionGuard {
            shared: Arc::clone(&shared),
            #[cfg(windows)]
            job_group,
        });

        Ok((
            Self {
                shared,
                writer_tx,
                _guard: guard,
            },
            event_rx,
        ))
    }

    pub fn session_id(&self) -> LspSessionId {
        self.shared.session_id
    }

    pub fn workspace_id(&self) -> WorkspaceId {
        self.shared.workspace_id
    }

    pub fn workspace_epoch(&self) -> WorkspaceEpoch {
        self.shared.workspace_epoch
    }

    pub fn pid(&self) -> Option<u32> {
        self.shared.pid
    }

    pub fn status(&self) -> LspLifecycleStatus {
        self.shared.status()
    }

    /// Runs the standard LSP `initialize` -> `initialized` handshake and returns negotiated
    /// server metadata and position encoding.
    pub async fn initialize(
        &self,
        workspace_root: &Path,
        client_name: &str,
        client_version: &str,
        preferred_encodings: &[LspPositionEncoding],
        cancel: Option<CancelToken>,
    ) -> Result<LspInitializeSummary, LspError> {
        let deadline = tokio::time::Instant::now() + self.shared.startup_timeout;
        let initialize = async {
            let params = build_initialize_params(
                workspace_root,
                client_name,
                client_version,
                preferred_encodings,
            );
            let result = self
                .send_request(
                    "initialize",
                    Some(params),
                    Some(self.shared.startup_timeout),
                    cancel.clone(),
                )
                .await?;

            let summary = parse_initialize_result(&result);
            self.send_notification("initialized", Some(serde_json::json!({})))
                .await?;
            Ok(summary)
        };
        let result = tokio::select! {
            biased;
            () = wait_for_cancel(cancel.as_ref()) => Err(LspError::Cancelled { method: "initialize".to_string() }),
            () = tokio::time::sleep_until(deadline) => Err(LspError::Timeout {
                method: "initialize".to_string(),
                timeout_ms: self.shared.startup_timeout.as_millis() as u64,
            }),
            result = initialize => result,
        };
        match &result {
            Ok(_) => self.shared.set_status(LspLifecycleStatus::Ready),
            Err(error) => self.shared.fail_transport(error.clone()),
        }
        result
    }

    /// Registers a JSON-RPC 2.0 request and enqueues it onto the ordered FIFO `stdin` writer,
    /// returning an `LspPendingRequest` handle that can be awaited independently. The timeout
    /// covers queue admission and response waiting, including time before `wait` is called.
    pub async fn start_request(
        &self,
        method: impl Into<String>,
        params: Option<Value>,
        timeout: Option<Duration>,
        cancel: Option<CancelToken>,
    ) -> Result<LspPendingRequest, LspError> {
        let method = method.into();
        let timeout = timeout.unwrap_or(self.shared.request_timeout);
        let deadline = tokio::time::Instant::now() + timeout;
        // Reserve before registering a waiter so dropping a blocked enqueue leaves no entry.
        let permit = tokio::select! {
            biased;
            () = wait_for_cancel(cancel.as_ref()) => {
                return Err(LspError::Cancelled { method });
            }
            () = tokio::time::sleep_until(deadline) => {
                return Err(LspError::Timeout {
                    method,
                    timeout_ms: timeout.as_millis() as u64,
                });
            }
            () = self.shared.force_kill.cancelled() => {
                return Err(self.shared.transport_error());
            }
            permit = self.writer_tx.reserve() => {
                permit.map_err(|_| self.shared.transport_error())?
            }
        };

        let id = JsonRpcId::Number(self.shared.next_request_id.fetch_add(1, Ordering::Relaxed));
        let (resp_tx, resp_rx) = oneshot::channel();

        // Atomically check closed state and register waiter BEFORE writing to stdin so fast
        // responses or concurrent server exits can never race.
        {
            let mut pending = self.shared.pending.lock().expect("pending mutex");
            if pending.closed {
                return Err(pending.close_error.clone().unwrap_or_else(|| {
                    LspError::ServerExited {
                        detail: pinara_core::tr!("engine.lsp.process_exited").to_string(),
                    }
                }));
            }
            pending.map.insert(id.clone(), resp_tx);
        }

        let msg = JsonRpcMessage::request(id.clone(), method.clone(), params);
        permit.send(WriterCommand::Send(msg));

        Ok(LspPendingRequest {
            id,
            method,
            resp_rx: Some(resp_rx),
            timeout,
            deadline,
            cancel,
            shared: Arc::clone(&self.shared),
            writer_tx: self.writer_tx.clone(),
            completed: false,
        })
    }

    /// Sends a JSON-RPC 2.0 request and awaits the correlated response, enforcing optional
    /// per-request timeout and cooperative cancellation (`$/cancelRequest`).
    pub async fn send_request(
        &self,
        method: impl Into<String>,
        params: Option<Value>,
        timeout: Option<Duration>,
        cancel: Option<CancelToken>,
    ) -> Result<Value, LspError> {
        self.start_request(method, params, timeout, cancel)
            .await?
            .wait()
            .await
    }

    /// Sends an ordered one-way JSON-RPC 2.0 notification.
    pub async fn send_notification(
        &self,
        method: impl Into<String>,
        params: Option<Value>,
    ) -> Result<(), LspError> {
        let method = method.into();
        let msg = JsonRpcMessage::notification(method.clone(), params);
        self.send_message(WriterCommand::Send(msg), &method).await
    }

    /// Sends a JSON-RPC 2.0 response to a server-initiated request (e.g.
    /// `window/workDoneProgress/create`, `client/registerCapability`).
    pub async fn respond_to_server(
        &self,
        id: JsonRpcId,
        result: Result<Value, JsonRpcError>,
    ) -> Result<(), LspError> {
        let msg = match result {
            Ok(val) => JsonRpcMessage::response_ok(id, val),
            Err(err) => JsonRpcMessage::response_err(id, err),
        };
        self.send_message(WriterCommand::Send(msg), "response")
            .await
    }

    async fn send_message(&self, command: WriterCommand, method: &str) -> Result<(), LspError> {
        let mut guard = LspSendGuard {
            shared: &self.shared,
            completed: false,
        };
        let result = tokio::select! {
            biased;
            () = self.shared.force_kill.cancelled() => Err(self.shared.transport_error()),
            result = tokio::time::timeout(self.shared.request_timeout, self.writer_tx.send(command)) => {
                match result {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(_)) => Err(self.shared.transport_error()),
                    Err(_) => Err(LspError::Timeout {
                        method: method.to_string(),
                        timeout_ms: self.shared.request_timeout.as_millis() as u64,
                    }),
                }
            }
        };
        guard.completed = true;
        if let Err(error) = &result {
            self.shared.fail_transport(error.clone());
        }
        result
    }

    pub(crate) fn request_timeout(&self) -> Duration {
        self.shared.request_timeout
    }

    /// Performs the LSP graceful shutdown sequence (`shutdown` request -> `exit` notification ->
    /// close stdin -> bounded wait), escalating to Windows Job Object process-tree termination if
    /// the server hangs.
    pub async fn shutdown(&self) -> LspExitOutcome {
        self.shared.shutting_down.store(true, Ordering::SeqCst);
        self.shared.set_status(LspLifecycleStatus::ShuttingDown);

        let shutdown_rpc_error = if self.shared.exited.load(Ordering::SeqCst) {
            None
        } else {
            let graceful = async {
                self.send_request("shutdown", None, Some(self.shared.shutdown_timeout), None)
                    .await?;
                self.send_notification("exit", None).await?;
                self.send_message(WriterCommand::CloseStdin, "exit").await
            };
            let result = tokio::time::timeout(self.shared.shutdown_timeout, graceful)
                .await
                .unwrap_or_else(|_| {
                    Err(LspError::Timeout {
                        method: "shutdown".to_string(),
                        timeout_ms: self.shared.shutdown_timeout.as_millis() as u64,
                    })
                });
            match result {
                Ok(()) => None,
                Err(error) => {
                    self.shared.fail_transport(error.clone());
                    Some(error.to_string())
                }
            }
        };

        let (status, job_cleanup_error) =
            match tokio::time::timeout(self.shared.kill_grace_period, self.wait_exit_internal())
                .await
            {
                Ok(res) => res,
                Err(_) => {
                    self.shared.force_kill.cancel();
                    self.wait_exit_internal().await
                }
            };

        self.shared.set_status(LspLifecycleStatus::Stopped);
        LspExitOutcome {
            status,
            shutdown_rpc_error,
            job_cleanup_error,
        }
    }

    /// Immediately terminates the LSP server and all descendant processes via Windows Job Object.
    pub async fn terminate(&self) -> LspExitOutcome {
        self.shared.shutting_down.store(true, Ordering::SeqCst);
        self.shared.fail_transport(self.shared.transport_error());
        let (status, job_cleanup_error) = self.wait_exit_internal().await;
        LspExitOutcome {
            status,
            shutdown_rpc_error: None,
            job_cleanup_error,
        }
    }

    /// Waits for the LSP server process to exit (either naturally or after shutdown/terminate).
    pub async fn wait_exit(&self) -> (ProcessExitStatus, Option<String>) {
        self.wait_exit_internal().await
    }

    /// Returns a snapshot of bounded `stderr` log entries collected from the server.
    pub fn stderr_entries(&self) -> Vec<LspStderrLine> {
        let guard = self.shared.stderr_log.lock().expect("stderr mutex");
        guard.entries().iter().cloned().collect()
    }

    /// Returns whether `stderr` logs exceeded the configured bounded buffer and dropped old lines.
    pub fn stderr_has_gaps(&self) -> bool {
        let guard = self.shared.stderr_log.lock().expect("stderr mutex");
        guard.has_gaps()
    }

    async fn wait_exit_internal(&self) -> (ProcessExitStatus, Option<String>) {
        let mut rx = self.shared.exit_watch_rx.clone();
        loop {
            if let Some(outcome) = rx.borrow_and_update().clone() {
                return outcome;
            }
            if rx.changed().await.is_err() {
                return (ProcessExitStatus::Terminated, None);
            }
        }
    }
}

fn cancel_pending_request_inner(
    shared: &SharedLspState,
    writer_tx: &mpsc::Sender<WriterCommand>,
    id: &JsonRpcId,
) {
    let removed = {
        let mut pending = shared.pending.lock().expect("pending mutex");
        pending.map.remove(id).is_some()
    };
    if removed {
        let id_json = match id {
            JsonRpcId::Number(n) => Value::from(*n),
            JsonRpcId::String(s) => Value::String(s.clone()),
        };
        let _ = writer_tx.try_send(WriterCommand::Send(JsonRpcMessage::notification(
            "$/cancelRequest",
            Some(serde_json::json!({ "id": id_json })),
        )));
    }
}

async fn run_writer_task(
    stdin: tokio::process::ChildStdin,
    mut rx: mpsc::Receiver<WriterCommand>,
    shared: Arc<SharedLspState>,
) {
    let mut writer = LspFrameWriter::new(stdin);
    let write_loop = async {
        while let Some(cmd) = rx.recv().await {
            let (method, result) = match cmd {
                WriterCommand::Send(msg) => {
                    if let JsonRpcMessage::Request(request) = &msg
                        && !shared
                            .pending
                            .lock()
                            .expect("pending mutex")
                            .map
                            .contains_key(&request.id)
                    {
                        continue;
                    }
                    let method = match &msg {
                        JsonRpcMessage::Request(request) => request.method.clone(),
                        JsonRpcMessage::Notification(notification) => notification.method.clone(),
                        JsonRpcMessage::Response(_) => "response".to_string(),
                    };
                    (
                        method,
                        tokio::time::timeout(shared.request_timeout, writer.write_message(&msg))
                            .await,
                    )
                }
                WriterCommand::CloseStdin => return,
            };
            let error = match result {
                Ok(Ok(())) => continue,
                Ok(Err(error)) => error,
                Err(_) => LspError::Timeout {
                    method,
                    timeout_ms: shared.request_timeout.as_millis() as u64,
                },
            };
            // A failed or interrupted frame leaves stdin unusable, including partial writes.
            shared.fail_transport(error);
            return;
        }
    };
    tokio::select! {
        biased;
        () = shared.force_kill.cancelled() => {}
        () = write_loop => {}
    }
}

pub(super) async fn wait_for_cancel(cancel: Option<&CancelToken>) {
    match cancel {
        Some(token) => token.cancelled().await,
        None => std::future::pending().await,
    }
}

async fn run_stdout_reader_task(
    stdout: tokio::process::ChildStdout,
    limits: pinara_core::LspFramingLimits,
    shared: Arc<SharedLspState>,
    event_tx: mpsc::Sender<LspServerEvent>,
) {
    tokio::select! {
        biased;
        () = shared.force_kill.cancelled() => {}
        () = read_stdout(stdout, limits, &shared, event_tx) => {}
    }
}

async fn read_stdout(
    stdout: tokio::process::ChildStdout,
    limits: pinara_core::LspFramingLimits,
    shared: &SharedLspState,
    event_tx: mpsc::Sender<LspServerEvent>,
) {
    let mut reader = LspFrameReader::new(stdout, limits);
    loop {
        match reader.read_message().await {
            Ok(Some(JsonRpcMessage::Response(resp))) => {
                let waiter = {
                    let mut pending = shared.pending.lock().expect("pending mutex");
                    pending.map.remove(&resp.id)
                };
                if let Some(tx) = waiter {
                    let _ = tx.send(resp.payload.map_err(LspError::from));
                } else {
                    tracing::debug!(
                        session_id = shared.session_id.0,
                        id = %resp.id,
                        "ignoring stale or unmatched LSP response"
                    );
                }
            }
            Ok(Some(JsonRpcMessage::Notification(notification))) => {
                let _ = event_tx
                    .send(LspServerEvent::Notification {
                        session_id: shared.session_id,
                        workspace_id: shared.workspace_id,
                        workspace_epoch: shared.workspace_epoch,
                        notification,
                    })
                    .await;
            }
            Ok(Some(JsonRpcMessage::Request(request))) => {
                let _ = event_tx
                    .send(LspServerEvent::ServerRequest {
                        session_id: shared.session_id,
                        workspace_id: shared.workspace_id,
                        workspace_epoch: shared.workspace_epoch,
                        request,
                    })
                    .await;
            }
            Ok(None) => {
                break;
            }
            Err(err) => {
                tracing::warn!(
                    session_id = shared.session_id.0,
                    error = %err,
                    "LSP stdout framing/protocol error"
                );
                shared.fail_transport(err.clone());
                let _ = event_tx.try_send(LspServerEvent::ProtocolError {
                    session_id: shared.session_id,
                    workspace_id: shared.workspace_id,
                    workspace_epoch: shared.workspace_epoch,
                    error: err,
                });
                break;
            }
        }
    }
}

async fn run_stderr_reader_task(
    mut stderr: tokio::process::ChildStderr,
    started: Instant,
    shared: Arc<SharedLspState>,
    event_tx: mpsc::Sender<LspServerEvent>,
) {
    let mut buf = [0u8; 4096];
    loop {
        let result = tokio::select! {
            biased;
            () = shared.force_kill.cancelled() => break,
            result = stderr.read(&mut buf) => result,
        };
        match result {
            Ok(0) => break,
            Ok(n) => {
                let text = crate::platform::decode_process_output_mixed(&buf[..n]);
                let elapsed_ms = started.elapsed().as_millis() as u64;
                {
                    let mut log = shared.stderr_log.lock().expect("stderr mutex");
                    log.push_chunk(&text, elapsed_ms);
                }
                // Never block stderr pipe draining if the consumer lags.
                let _ = event_tx.try_send(LspServerEvent::StderrChunk {
                    session_id: shared.session_id,
                    workspace_id: shared.workspace_id,
                    workspace_epoch: shared.workspace_epoch,
                    text,
                });
            }
            Err(_) => break,
        }
    }
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let mut log = shared.stderr_log.lock().expect("stderr mutex");
    log.flush_pending(elapsed_ms);
}

async fn run_process_monitor_task(
    mut process_handle: LspProcessHandle,
    exit_watch_tx: watch::Sender<Option<(ProcessExitStatus, Option<String>)>>,
    shared: Arc<SharedLspState>,
    event_tx: mpsc::Sender<LspServerEvent>,
) {
    let (status, job_cleanup_error) = tokio::select! {
        exit_status = process_handle.wait() => {
            let (_, cleanup_error) = process_handle.terminate_tree(shared.kill_grace_period).await;
            (exit_status, cleanup_error)
        },
        () = shared.force_kill.cancelled() => {
            process_handle.terminate_tree(shared.kill_grace_period).await
        }
    };

    shared.exited.store(true, Ordering::SeqCst);
    shared.force_kill.cancel();

    let exit_detail = format!("{status:?}");
    {
        let mut pending = shared.pending.lock().expect("pending mutex");
        pending.fail_all(LspError::ServerExited {
            detail: exit_detail.clone(),
        });
    }

    let expected_stop = shared.shutting_down.load(Ordering::SeqCst);
    if expected_stop
        || (matches!(status, ProcessExitStatus::Exited(0))
            && !matches!(shared.status(), LspLifecycleStatus::Failed { .. }))
    {
        shared.set_status(LspLifecycleStatus::Stopped);
    } else if !matches!(shared.status(), LspLifecycleStatus::Failed { .. }) {
        shared.set_status(LspLifecycleStatus::Failed {
            reason: pinara_core::tr!("engine.lsp.process_abnormal_exit", detail = exit_detail),
        });
    }

    let _ = exit_watch_tx.send(Some((status.clone(), job_cleanup_error.clone())));
    let _ = tokio::time::timeout(
        shared.kill_grace_period,
        event_tx.send(LspServerEvent::Exited {
            session_id: shared.session_id,
            workspace_id: shared.workspace_id,
            workspace_epoch: shared.workspace_epoch,
            status,
            job_cleanup_error,
        }),
    )
    .await;
}
