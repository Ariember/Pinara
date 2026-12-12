use std::{
    collections::{HashMap, VecDeque},
    io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStderr, Command},
    sync::mpsc,
    time::timeout,
};

use super::{
    DebugEvent, DebugState, SourceLine,
    control::{extract_raw_mi_source_fields, field_text, resolve_mi_raw_source_pair_sync, tuple},
    gdb_mi::{AsyncKind, MiCommands, MiDecoder, MiField, MiRecord, MiResult, MiValue, StreamKind},
};

pub(super) const DEADLINE: Duration = Duration::from_secs(15);

/// Spawn both backends suspended on Windows and keep the job alive until both have exited.
pub(super) struct DebugProcesses {
    #[cfg(windows)]
    job: crate::platform::windows::WindowsJobGroup,
}

impl DebugProcesses {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            #[cfg(windows)]
            job: crate::platform::windows::WindowsJobGroup::create()?,
        })
    }

    pub fn spawn(&self, executable: &Path, args: &[String], cwd: &Path) -> io::Result<Child> {
        let mut command = Command::new(executable);
        command
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(crate::platform::windows::CHILD_CREATION_FLAGS);
        let child = command.spawn()?;
        #[cfg(windows)]
        {
            self.job.assign_process(
                child
                    .raw_handle()
                    .ok_or_else(|| io::Error::other("missing process handle"))?,
            )?;
            crate::platform::windows::resume_process_threads(
                child
                    .id()
                    .ok_or_else(|| io::Error::other("missing process id"))?,
            )?;
        }
        Ok(child)
    }
}

pub(super) type ServerLog = Lines<BufReader<ChildStderr>>;

pub(super) async fn wait_ready(log: &mut ServerLog, port: u16) -> Result<(), String> {
    let ready = format!("Listening on port {port} for gdb connections");
    timeout(DEADLINE, async {
        let mut last = String::new();
        while let Some(line) = log.next_line().await.map_err(|e| e.to_string())? {
            if line.strip_prefix("Info : ") == Some(&ready) || line.contains(&ready) {
                return Ok(());
            }
            if !line.is_empty() {
                last = line;
            }
        }
        Err(pinara_core::tr!(
            "engine.debug.openocd_not_listening",
            last = last
        ))
    })
    .await
    .map_err(|_| pinara_core::tr!("engine.debug.openocd_listen_timeout").to_owned())?
}

pub(super) async fn server_failure(
    log: &mut Lines<impl tokio::io::AsyncBufRead + Unpin>,
) -> String {
    loop {
        match log.next_line().await {
            Ok(Some(line))
                if line.contains("Polling target") && line.contains("failed")
                    || line.contains("target not examined")
                    || line.contains("LIBUSB_ERROR_NO_DEVICE") =>
            {
                return line;
            }
            Ok(Some(line)) => tracing::debug!(%line, "OpenOCD"),
            Ok(None) => return pinara_core::tr!("engine.debug.openocd_exited").into(),
            Err(e) => {
                return pinara_core::tr!("engine.debug.openocd_read_output_failed", err = e);
            }
        }
    }
}

pub struct Gdb {
    pub session_id: pinara_core::TaskId,
    pub workspace_root: PathBuf,
    pub working_dir: PathBuf,
    pub resolved_mi_paths: Arc<Mutex<HashMap<Vec<u8>, PathBuf>>>,
    stdin: std::pin::Pin<Box<dyn tokio::io::AsyncWrite + Send>>,
    stdout: std::pin::Pin<Box<dyn tokio::io::AsyncRead + Send>>,
    decoder: MiDecoder,
    buffered: VecDeque<Result<MiRecord, String>>,
    commands: MiCommands,
    pub target: Option<DebugState>,
    pub detached: bool,
    pub disconnect_requested: bool,
    pub exec_sequence: u64,
    pub stopped_thread: Option<String>,
    pub stop_frame: Option<(String, Option<SourceLine>)>,
    pub pending_entry_stop: Option<(Option<String>, String)>,
    pub entry_reached: bool,
    pub live_events: Option<mpsc::UnboundedSender<DebugEvent>>,
    capturing_stream: bool,
    captured_stream: String,
    pub mi_observer: Option<mpsc::UnboundedSender<String>>,
    pub last_console_output: String,
}

impl Gdb {
    pub fn new(
        child: &mut Child,
        session_id: pinara_core::TaskId,
        workspace_root: PathBuf,
        working_dir: PathBuf,
    ) -> Self {
        let mut gdb = Self::from_pipes(
            child.stdin.take().expect("piped stdin"),
            child.stdout.take().expect("piped stdout"),
            session_id,
        );
        gdb.workspace_root = workspace_root;
        gdb.working_dir = working_dir;
        gdb
    }

    pub fn from_pipes(
        stdin: impl tokio::io::AsyncWrite + Send + 'static,
        stdout: impl tokio::io::AsyncRead + Send + 'static,
        session_id: pinara_core::TaskId,
    ) -> Self {
        Self {
            session_id,
            workspace_root: PathBuf::new(),
            working_dir: PathBuf::new(),
            resolved_mi_paths: Arc::default(),
            stdin: Box::pin(stdin),
            stdout: Box::pin(stdout),
            decoder: Default::default(),
            buffered: Default::default(),
            commands: Default::default(),
            target: None,
            detached: false,
            disconnect_requested: false,
            exec_sequence: 0,
            stopped_thread: None,
            stop_frame: None,
            pending_entry_stop: None,
            entry_reached: false,
            live_events: None,
            capturing_stream: false,
            captured_stream: String::new(),
            mi_observer: None,
            last_console_output: String::new(),
        }
    }

    pub(super) async fn resolve_source_line(&mut self, fields: &[MiField]) -> Option<SourceLine> {
        let (fullname, file, line) = extract_raw_mi_source_fields(fields)?;
        {
            let guard = self
                .resolved_mi_paths
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for raw in [fullname.as_deref(), file.as_deref()].into_iter().flatten() {
                if let Some(cached) = guard.get(raw) {
                    return Some(SourceLine {
                        path: cached.clone(),
                        line,
                    });
                }
            }
        }
        let ws = self.workspace_root.clone();
        let cwd = self.working_dir.clone();
        let cache = Arc::clone(&self.resolved_mi_paths);
        tokio::task::spawn_blocking(move || {
            let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            resolve_mi_raw_source_pair_sync(
                fullname.as_deref(),
                file.as_deref(),
                line,
                Some(&ws),
                Some(&cwd),
                &mut guard,
            )
        })
        .await
        .ok()
        .flatten()
    }

    fn pipe_error(&mut self, error: io::Error) -> String {
        self.detached = true;
        self.commands.disconnected();
        pinara_core::tr!("engine.debug.gdb_pipe_broken", err = error)
    }

    async fn record(&mut self) -> Result<MiRecord, String> {
        loop {
            if let Some(result) = self.buffered.pop_front() {
                return result;
            }
            let mut bytes = [0; 4096];
            let n = self
                .stdout
                .read(&mut bytes)
                .await
                .map_err(|e| self.pipe_error(e))?;
            if n == 0 {
                self.detached = true;
                self.commands.process_exited();
                return Err(pinara_core::tr!("engine.debug.gdb_stream_closed").into());
            }
            self.decoder.push(&bytes[..n], |record| {
                self.buffered.push_back(record.map_err(|e| e.to_string()))
            });
        }
    }

    // Return true only when the one outstanding token was delivered.
    pub(super) async fn read(&mut self) -> Result<bool, String> {
        let record = self.record().await?;
        match self.commands.route(record, Instant::now()) {
            None => return Ok(true),
            Some(MiRecord::Async {
                kind: AsyncKind::Exec,
                data,
                ..
            }) if matches!(data.class.as_str(), "running" | "stopped") => {
                self.exec_sequence += 1;
                let mut hit_entry_now = false;
                let state = if data.class == "running" {
                    self.stopped_thread = None;
                    self.stop_frame = None;
                    DebugState::Running
                } else {
                    let reason = field_text(&data.fields, "reason").unwrap_or_default();
                    let frame_fields = tuple(&data.fields, "frame");
                    if let Some((expected_bkpt, expected_sym)) = &self.pending_entry_stop {
                        let bkptno = field_text(&data.fields, "bkptno");
                        let func = frame_fields.and_then(|f| field_text(f, "func"));
                        let matched_bkpt = expected_bkpt
                            .as_deref()
                            .is_some_and(|exp| bkptno.as_deref() == Some(exp));
                        let matched_sym = func.as_deref() == Some(expected_sym.as_str());
                        if reason == "breakpoint-hit" && (matched_bkpt || matched_sym) {
                            hit_entry_now = true;
                            self.pending_entry_stop = None;
                        }
                    }
                    self.stopped_thread = field_text(&data.fields, "thread-id");
                    let resolved_src = match frame_fields {
                        Some(frame) => self.resolve_source_line(frame).await,
                        None => None,
                    };
                    self.stop_frame = Some((reason, resolved_src));
                    DebugState::Halted
                };
                self.target = Some(state);
                if let Some(events) = &self.live_events {
                    let _ = events.send(DebugEvent::State(state));
                    self.publish_frame(events);
                    if hit_entry_now {
                        let _ = events.send(DebugEvent::EntryReached);
                    }
                } else if hit_entry_now {
                    self.entry_reached = true;
                }
            }
            Some(MiRecord::Async {
                kind: AsyncKind::Notify,
                data,
                ..
            }) if data.class == "thread-group-exited" => {
                self.target = None;
                self.detached = true;
                if !self.disconnect_requested {
                    self.commands.disconnected();
                    return Err(pinara_core::tr!("engine.debug.gdb_target_disconnected").into());
                }
            }
            Some(MiRecord::Stream {
                kind: StreamKind::Console,
                text,
            }) => {
                let lossy = String::from_utf8_lossy(&text);
                if self.last_console_output.len() < 4096 {
                    self.last_console_output.push_str(&lossy);
                }
                if self.capturing_stream && self.captured_stream.len() < 64 * 1024 {
                    self.captured_stream.push_str(&lossy);
                }
            }
            Some(MiRecord::Stream {
                kind: StreamKind::Target,
                text,
            }) => {
                let lossy = String::from_utf8_lossy(&text);
                if self.capturing_stream && self.captured_stream.len() < 64 * 1024 {
                    self.captured_stream.push_str(&lossy);
                }
                tracing::debug!(message = %lossy, "GDB target");
            }
            Some(MiRecord::Stream {
                kind: StreamKind::Log,
                text,
            }) if self.capturing_stream && self.captured_stream.len() < 64 * 1024 => {
                self.captured_stream
                    .push_str(&String::from_utf8_lossy(&text));
            }
            _ => {}
        }
        Ok(false)
    }

    pub async fn request(&mut self, name: &str, args: &[&str]) -> Result<MiResult, String> {
        timeout(DEADLINE, async {
            self.last_console_output.clear();
            let cmd = self
                .commands
                .issue(name, args, Instant::now() + DEADLINE)
                .map_err(|e| e.to_string())?;
            if let Some(obs) = &self.mi_observer {
                let _ = obs.send(cmd.line.trim_end_matches(['\r', '\n']).to_owned());
            }
            self.stdin
                .write_all(cmd.line.as_bytes())
                .await
                .map_err(|e| self.pipe_error(e))?;
            self.stdin.flush().await.map_err(|e| self.pipe_error(e))?;
            while !self.read().await? {}
            cmd.response().await.map_err(|e| e.to_string())
        })
        .await
        .map_err(|_| {
            self.commands.expire(Instant::now());
            pinara_core::tr!("engine.debug.gdb_command_timeout", name = name)
        })?
    }

    pub async fn command(&mut self, name: &str, args: &[&str], class: &str) -> Result<(), String> {
        let result = self.request(name, args).await?;
        if result.class != class {
            return Err(format!("{name}: {}", error_message(result)));
        }
        Ok(())
    }

    pub async fn request_bytes(&mut self, name: &str, args: &[&[u8]]) -> Result<MiResult, String> {
        timeout(DEADLINE, async {
            self.last_console_output.clear();
            let cmd = self
                .commands
                .issue_bytes(name, args, Instant::now() + DEADLINE)
                .map_err(|e| e.to_string())?;
            if let Some(obs) = &self.mi_observer {
                let _ = obs.send(
                    String::from_utf8_lossy(&cmd.line)
                        .trim_end_matches(['\r', '\n'])
                        .to_owned(),
                );
            }
            self.stdin
                .write_all(&cmd.line)
                .await
                .map_err(|e| self.pipe_error(e))?;
            self.stdin.flush().await.map_err(|e| self.pipe_error(e))?;
            while !self.read().await? {}
            cmd.response().await.map_err(|e| e.to_string())
        })
        .await
        .map_err(|_| {
            self.commands.expire(Instant::now());
            pinara_core::tr!("engine.debug.gdb_command_timeout", name = name)
        })?
    }

    pub async fn command_bytes(
        &mut self,
        name: &str,
        args: &[&[u8]],
        class: &str,
    ) -> Result<(), String> {
        let result = self.request_bytes(name, args).await?;
        if result.class != class {
            return Err(format!("{name}: {}", error_message(result)));
        }
        Ok(())
    }

    pub async fn monitor(&mut self, text: &str) -> Result<(), String> {
        self.command(
            "-interpreter-exec",
            &["console", &format!("monitor {text}")],
            "done",
        )
        .await
    }

    pub async fn monitor_with_output(&mut self, text: &str) -> Result<String, (String, String)> {
        self.console_with_output(&format!("monitor {text}")).await
    }

    pub async fn console_with_output(&mut self, cmd: &str) -> Result<String, (String, String)> {
        self.captured_stream.clear();
        self.capturing_stream = true;
        let res = self.request("-interpreter-exec", &["console", cmd]).await;
        self.capturing_stream = false;
        let captured = std::mem::take(&mut self.captured_stream);
        match res {
            Ok(reply) if reply.class == "done" => Ok(captured),
            Ok(reply) => Err((error_message(reply), captured)),
            Err(err) => Err((err, captured)),
        }
    }

    pub async fn wait_target(&mut self, target: DebugState) -> Result<(), String> {
        timeout(DEADLINE, async {
            while self.target != Some(target) {
                if self.detached {
                    return Err(pinara_core::tr!("engine.debug.gdb_target_disconnected").into());
                }
                self.read().await?;
            }
            Ok(())
        })
        .await
        .map_err(|_| {
            pinara_core::tr!(
                "engine.debug.wait_target_state_timeout",
                state = format!("{target:?}")
            )
        })?
    }

    pub fn publish_frame(&self, events: &mpsc::UnboundedSender<DebugEvent>) {
        if let Some((reason, source)) = &self.stop_frame {
            let _ = events.send(DebugEvent::Stopped {
                stop: super::StopId {
                    session: self.session_id,
                    generation: self.exec_sequence,
                },
                reason: reason.clone(),
                source: source.clone(),
            });
        }
    }

    pub async fn wait_exec_after(&mut self, before: u64) -> Result<(), String> {
        timeout(DEADLINE, async {
            while self.exec_sequence == before {
                if self.detached {
                    return Err(pinara_core::tr!("engine.debug.gdb_target_disconnected").into());
                }
                self.read().await?;
            }
            Ok(())
        })
        .await
        .map_err(|_| pinara_core::tr!("engine.debug.wait_gdb_exec_timeout").to_string())?
    }
}

pub(super) fn error_message(result: MiResult) -> String {
    for field in result.fields {
        if field.name == "msg"
            && let MiValue::Const(value) = field.value
        {
            return String::from_utf8_lossy(&value).into_owned();
        }
    }
    pinara_core::tr!("engine.debug.unexpected_mi_response", class = result.class)
}

#[cfg(test)]
#[path = "tests/transport.rs"]
mod tests;
