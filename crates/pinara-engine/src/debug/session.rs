use pinara_core::{
    BuildArtifact, DebugUnavailableReason, DeviceBackendKind, DeviceBackendPreference,
    DeviceBackendRouter, DeviceOperationKind, ElfLoadSegment, FlashOptions, OpenOcdDebugFlashPlan,
    OutputLimits, ProbeSelector, ProcessExitStatus, ProcessRequest, ProgramImageFormat,
    ProgramImageRef, ProgramMemorySegment, TargetChipSpec, TaskId, WorkspaceEpoch, WorkspaceId,
    build_openocd_debug_args_for_chip, build_openocd_debug_flash_plan_in_dir,
    build_pyocd_flash_plan, build_pyocd_gdbserver_args, extract_program_image_segments_from_bytes,
    find_device_profile, find_target_chip, parse_pyocd_output, validate_artifact_for_write_backend,
};
use std::{
    ffi::OsString,
    net::{SocketAddr, TcpListener},
    path::{Path, PathBuf},
    process::ExitStatus,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{self, AsyncBufReadExt, BufReader},
    process::Child,
    sync::{mpsc, oneshot},
    time::timeout,
};

use super::live::LiveRttController;
use super::transport::{DEADLINE, DebugProcesses, Gdb, server_failure, wait_ready};
use super::{BreakpointCommand, BreakpointEdit, DebugCommand, DebugControls, DebugEvent};
use crate::{
    flash::{DeviceLockRegistry, verify_artifact_snapshot},
    persistence::ArtifactStore,
    process::{CancelToken, ProcessRunner},
};

#[derive(Clone, Debug)]
pub enum DebugMode {
    Launch { stop_at: Option<String> },
    AttachAndHalt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopPolicy {
    Resume,
    KeepHalted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DebugState {
    Preparing,
    Connecting,
    Programming,
    Verifying,
    Verified,
    Halted,
    Running,
    EntryUnavailable,
    Stopping,
    Disconnected,
    Failed,
    Idle,
}

impl DebugState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Preparing => pinara_core::tr!("engine.debug.state_preparing"),
            Self::Connecting => pinara_core::tr!("engine.debug.state_connecting"),
            Self::Programming => pinara_core::tr!("engine.debug.state_programming"),
            Self::Verifying => pinara_core::tr!("engine.debug.state_verifying"),
            Self::Verified => pinara_core::tr!("engine.debug.state_verified"),
            Self::Halted => pinara_core::tr!("engine.debug.state_halted"),
            Self::Running => pinara_core::tr!("engine.debug.state_running"),
            Self::EntryUnavailable => pinara_core::tr!("engine.debug.state_entry_unavailable"),
            Self::Stopping => pinara_core::tr!("engine.debug.state_stopping"),
            Self::Disconnected => pinara_core::tr!("engine.debug.state_disconnected"),
            Self::Failed => pinara_core::tr!("engine.debug.state_failed"),
            Self::Idle => pinara_core::tr!("engine.debug.state_idle"),
        }
    }
}

pub struct DebugRequest {
    pub task_id: TaskId,
    pub workspace_id: WorkspaceId,
    pub profile_id: String,
    pub probe_selector: ProbeSelector,
    pub artifact: BuildArtifact,
    pub openocd: PathBuf,
    pub openocd_scripts_dirs: Vec<PathBuf>,
    pub gdb: PathBuf,
    pub mode: DebugMode,
}

/// Decoupled v0.2 debug session request routed via `DeviceBackendRouter` (`TargetChipSpec` × `ProbeSelector` × `OpenOcd`/`PyOcdPack`).
pub struct RoutedDebugRequest {
    pub task_id: TaskId,
    pub workspace_id: WorkspaceId,
    pub chip: TargetChipSpec,
    pub probe_selector: ProbeSelector,
    pub backend_preference: DeviceBackendPreference,
    pub artifact: BuildArtifact,
    pub openocd: Option<PathBuf>,
    pub openocd_scripts_dir: Option<PathBuf>,
    pub pyocd: Option<PathBuf>,
    pub gdb: PathBuf,
    pub mode: DebugMode,
}

impl DebugRequest {
    pub fn into_routed(self) -> Result<RoutedDebugRequest, String> {
        let chip = find_target_chip(&self.profile_id)
            .or_else(|| find_device_profile(&self.profile_id).map(|p| p.to_target_chip_spec()))
            .ok_or_else(|| {
                pinara_core::tr!("engine.debug.chip_not_found", chip = self.profile_id)
            })?;
        let openocd_scripts_dir = crate::tools::resolve_openocd_scripts_dir_sync(&self.openocd);
        Ok(RoutedDebugRequest {
            task_id: self.task_id,
            workspace_id: self.workspace_id,
            chip,
            probe_selector: self.probe_selector,
            backend_preference: DeviceBackendPreference::Auto,
            artifact: self.artifact,
            openocd: Some(self.openocd),
            openocd_scripts_dir,
            pyocd: None,
            gdb: self.gdb,
            mode: self.mode,
        })
    }
}

/// Dropping the stop sender requests the default resume-and-disconnect policy.
pub async fn run_debug_session(
    request: DebugRequest,
    locks: &DeviceLockRegistry,
    artifacts: &ArtifactStore,
    stop: oneshot::Receiver<StopPolicy>,
    events: mpsc::UnboundedSender<DebugState>,
) -> Result<StopPolicy, String> {
    let (_, commands) = mpsc::unbounded_channel();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let controls = DebugControls {
        initial: Vec::new(),
        commands,
        events: tx,
    };
    let (result, ()) = tokio::join!(
        run_interactive_debug_session(request, locks, artifacts, stop, controls),
        async {
            while let Some(event) = rx.recv().await {
                if let DebugEvent::State(state) = event {
                    let _ = events.send(state);
                }
            }
        }
    );
    result
}

pub async fn run_interactive_debug_session(
    request: DebugRequest,
    locks: &DeviceLockRegistry,
    artifacts: &ArtifactStore,
    stop: oneshot::Receiver<StopPolicy>,
    controls: DebugControls,
) -> Result<StopPolicy, String> {
    run_interactive_debug_session_with_mi_observer(request, locks, artifacts, stop, controls, None)
        .await
}

pub async fn run_interactive_debug_session_with_mi_observer(
    request: DebugRequest,
    locks: &DeviceLockRegistry,
    artifacts: &ArtifactStore,
    stop: oneshot::Receiver<StopPolicy>,
    controls: DebugControls,
    mi_observer: Option<mpsc::UnboundedSender<String>>,
) -> Result<StopPolicy, String> {
    match request.into_routed() {
        Ok(routed) => {
            run_routed_interactive_debug_session_with_mi_observer(
                routed,
                locks,
                artifacts,
                stop,
                controls,
                mi_observer,
            )
            .await
        }
        Err(err) => {
            let _ = controls
                .events
                .send(DebugEvent::State(DebugState::Preparing));
            let _ = controls.events.send(DebugEvent::State(DebugState::Failed));
            let _ = controls
                .events
                .send(DebugEvent::State(DebugState::Stopping));
            let _ = controls.events.send(DebugEvent::State(DebugState::Idle));
            Err(err)
        }
    }
}

pub async fn run_routed_interactive_debug_session(
    request: RoutedDebugRequest,
    locks: &DeviceLockRegistry,
    artifacts: &ArtifactStore,
    stop: oneshot::Receiver<StopPolicy>,
    controls: DebugControls,
) -> Result<StopPolicy, String> {
    run_routed_interactive_debug_session_with_mi_observer(
        request, locks, artifacts, stop, controls, None,
    )
    .await
}

pub async fn run_routed_interactive_debug_session_with_mi_observer(
    request: RoutedDebugRequest,
    locks: &DeviceLockRegistry,
    artifacts: &ArtifactStore,
    stop: oneshot::Receiver<StopPolicy>,
    mut controls: DebugControls,
    mi_observer: Option<mpsc::UnboundedSender<String>>,
) -> Result<StopPolicy, String> {
    let events = controls.events.clone();
    let _ = events.send(DebugEvent::State(DebugState::Preparing));
    let mut failure = DebugState::Failed;
    let result = session(
        &request,
        locks,
        artifacts,
        stop,
        &mut controls,
        &mut failure,
        mi_observer,
    )
    .await;
    if result.is_err() {
        let _ = events.send(DebugEvent::State(failure));
        let _ = events.send(DebugEvent::State(DebugState::Stopping));
    }
    let _ = events.send(DebugEvent::State(DebugState::Idle));
    result
}

async fn session(
    request: &RoutedDebugRequest,
    locks: &DeviceLockRegistry,
    artifacts: &ArtifactStore,
    mut stop: oneshot::Receiver<StopPolicy>,
    controls: &mut DebugControls,
    failure: &mut DebugState,
    mi_observer: Option<mpsc::UnboundedSender<String>>,
) -> Result<StopPolicy, String> {
    let events = controls.events.clone();
    let route = DeviceBackendRouter::route(
        &request.chip,
        &request.probe_selector,
        DeviceOperationKind::Debug,
        request.backend_preference,
    )
    .map_err(|e| e.to_string())?;

    if let Some(reason) = request.artifact.debug_unavailable_reason() {
        let msg = match reason {
            DebugUnavailableReason::MissingDebugLine => {
                pinara_core::tr!("engine.debug.artifact_missing_debug_line")
            }
            DebugUnavailableReason::SplitDebugReference => {
                pinara_core::tr!("engine.debug.artifact_split_dwarf_unsupported")
            }
            DebugUnavailableReason::UnsupportedCompressedDebug => {
                pinara_core::tr!("engine.debug.artifact_compressed_dwarf_unsupported")
            }
            DebugUnavailableReason::ModifiedDuringBuild
            | DebugUnavailableReason::SectionsUnparsed
            | DebugUnavailableReason::MissingDebugInfo => {
                pinara_core::tr!("engine.debug.artifact_requires_dwarf_and_stable")
            }
        };
        return Err(msg.into());
    }
    let _pin = artifacts.pin_artifact(&request.artifact);
    verify_artifact_snapshot(&request.artifact).await?;

    let program_image = request.artifact.program_image_ref();
    let expected_launch_segments = if matches!(request.mode, DebugMode::Launch { .. }) {
        validate_artifact_for_write_backend(&route.chip, route.backend, &request.artifact)?;
        let img_bytes = tokio::fs::read(program_image.path)
            .await
            .map_err(|e| e.to_string())?;
        extract_program_image_segments_from_bytes(
            program_image.format,
            program_image.base_address,
            &img_bytes,
        )?
    } else {
        Vec::new()
    };

    let mut effective_selector = route.probe.clone();
    let _lease = locks
        .try_acquire(
            &effective_selector,
            request.task_id,
            request.workspace_id,
            DeviceOperationKind::Debug,
            pinara_core::tr!("engine.debug.op_source_debug"),
        )
        .map_err(|e| e.to_string())?;
    if requested_stop(&mut stop).is_some() {
        return Err(pinara_core::tr!("engine.debug.cancelled_before_connect").into());
    }

    let symbol_elf_path = request.artifact.symbol_elf_path();
    let elf_bytes = Arc::new(tokio::fs::read(symbol_elf_path).await.map_err(|err| {
        pinara_core::tr!(
            "engine.flash.snapshot_elf_unreadable",
            path = symbol_elf_path.display(),
            err = err
        )
    })?);
    let cwd = symbol_elf_path
        .parent()
        .ok_or_else(|| pinara_core::tr!("engine.debug.snapshot_missing_parent_dir"))?;
    let flash_plan = build_openocd_debug_flash_plan_in_dir(&request.artifact, Some(cwd))
        .map_err(|e| e.to_string())?;

    if route.backend == DeviceBackendKind::PyOcdPack {
        let pyocd_exe = request
            .pyocd
            .as_ref()
            .ok_or_else(|| pinara_core::tr!("devices.flash.err_detect_pyocd").to_string())?;
        let probe_cancel = CancelToken::new();
        let exact_uid = {
            let probe_fut = crate::flash::resolve_exact_pyocd_probe_uid(
                request.task_id,
                request.workspace_id,
                WorkspaceEpoch(0),
                pyocd_exe,
                cwd,
                &effective_selector,
                15,
                probe_cancel.clone(),
            );
            tokio::pin!(probe_fut);
            tokio::select! {
                biased;
                _ = &mut stop => {
                    probe_cancel.cancel();
                    let _ = (&mut probe_fut).await;
                    return Err(pinara_core::tr!("engine.debug.cancelled_before_connect").into());
                }
                res = &mut probe_fut => res.map_err(|(_, _, msg)| msg)?,
            }
        };
        if requested_stop(&mut stop).is_some() {
            return Err(pinara_core::tr!("engine.debug.cancelled_before_connect").into());
        }
        effective_selector = ProbeSelector::with_serial(effective_selector.probe_kind, exact_uid);
    }

    // When launching on pyOCD with a separate `.bin`/`.hex` program image, program the device
    // image with `--no-reset` before opening the GDB server while keeping `symbol_elf` strictly
    // for GDB DWARF symbols, wiring UI stop cancellation directly into the pre-flash subprocess.
    let mut preflashed_on_pyocd = false;
    if route.backend == DeviceBackendKind::PyOcdPack
        && matches!(request.mode, DebugMode::Launch { .. })
        && program_image.is_separate_from_symbols
    {
        let pyocd_exe = request
            .pyocd
            .as_ref()
            .ok_or_else(|| pinara_core::tr!("devices.flash.err_detect_pyocd").to_string())?;
        let _ = events.send(DebugEvent::State(DebugState::Programming));
        let flash_args = build_pyocd_flash_plan(
            &route.chip,
            &effective_selector,
            &program_image,
            &FlashOptions {
                verify: true,
                reset_and_run: false,
                ..Default::default()
            },
        )
        .map_err(|e| e.to_string())?;
        let mut req = ProcessRequest::new(
            request.task_id,
            pyocd_exe.as_os_str().to_os_string(),
            cwd.to_path_buf(),
        );
        req.workspace_id = request.workspace_id;
        req.args = flash_args.iter().map(OsString::from).collect();
        req.timeout_policy.wall_timeout = Some(Duration::from_secs(90));
        req.output_limits = OutputLimits {
            max_stdout_bytes: 1024 * 1024,
            max_stderr_bytes: 1024 * 1024,
        };
        let preflash_cancel = CancelToken::new();
        let runner = ProcessRunner::new();
        let run_fut = runner.run(req, preflash_cancel.clone(), None);
        tokio::pin!(run_fut);
        let res = tokio::select! {
            biased;
            _ = &mut stop => {
                preflash_cancel.cancel();
                let _ = (&mut run_fut).await;
                return Err(pinara_core::tr!("engine.debug.cancelled_before_connect").into());
            }
            res = &mut run_fut => res,
        };
        if requested_stop(&mut stop).is_some() || matches!(res.status, ProcessExitStatus::Cancelled)
        {
            return Err(pinara_core::tr!("engine.debug.cancelled_before_connect").into());
        }
        let combined = format!("{}\n{}", res.stdout_lossy(), res.stderr_lossy());
        let parsed = parse_pyocd_output(&combined);
        if !matches!(res.status, ProcessExitStatus::Exited(0))
            || !parsed.programming_finished
            || parsed.programming_failed
        {
            return Err(format!("pyOCD flash failed: {}", combined.trim()));
        }
        preflashed_on_pyocd = true;
    }

    if requested_stop(&mut stop).is_some() {
        return Err(pinara_core::tr!("engine.debug.cancelled_before_connect").into());
    }

    let gdb_listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
    let port = gdb_listener.local_addr().map_err(|e| e.to_string())?.port();

    let (server_exe, server_args, server_label, tcl_rpc_addr) = match route.backend {
        DeviceBackendKind::OpenOcd => {
            let tcl_listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
            let tcl_addr: SocketAddr = tcl_listener.local_addr().map_err(|e| e.to_string())?;
            drop((gdb_listener, tcl_listener));
            let exe = request
                .openocd
                .as_ref()
                .ok_or_else(|| pinara_core::tr!("devices.flash.err_detect_openocd").to_string())?;
            let search_dirs = crate::tools::resolve_bound_openocd_search_dirs(
                exe,
                request.openocd_scripts_dir.as_deref(),
                &[],
            )?;
            let mut args = build_openocd_debug_args_for_chip(
                &route.chip,
                &effective_selector,
                port,
                None,
                &search_dirs,
            )
            .map_err(|e| e.to_string())?;
            args.extend(["-c".into(), format!("tcl port {}", tcl_addr.port())]);
            (exe, args, "OpenOCD", Some(tcl_addr))
        }
        DeviceBackendKind::PyOcdPack => {
            drop(gdb_listener);
            let exe = request
                .pyocd
                .as_ref()
                .ok_or_else(|| pinara_core::tr!("devices.flash.err_detect_pyocd").to_string())?;
            let args = build_pyocd_gdbserver_args(&route.chip, &effective_selector, port)
                .map_err(|e| e.to_string())?;
            (exe, args, "pyOCD", None)
        }
        DeviceBackendKind::CubeProgrammerCli => {
            return Err(pinara_core::tr!("core.flash.err_cube_no_gdb_server").into());
        }
    };

    let _ = events.send(DebugEvent::State(DebugState::Connecting));
    let group = DebugProcesses::new().map_err(|e| e.to_string())?;
    let mut server = group
        .spawn(server_exe, &server_args, cwd)
        .map_err(|e| format!("{server_label}: {e}"))?;

    let (line_tx, line_rx) = mpsc::unbounded_channel::<String>();
    let stdout = server.stdout.take().expect("piped stdout");
    let stderr = server.stderr.take().expect("piped stderr");
    let mut openocd_log = if route.backend == DeviceBackendKind::PyOcdPack {
        let tx_out = line_tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                let _ = tx_out.send(l);
            }
        });
        let tx_err = line_tx;
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                let _ = tx_err.send(l);
            }
        });
        None
    } else {
        drop(line_tx);
        tokio::spawn(async move {
            let _ = io::copy(&mut BufReader::new(stdout), &mut io::sink()).await;
        });
        Some(BufReader::new(stderr).lines())
    };
    let mut pyocd_rx = line_rx;

    let result = async {
        match route.backend {
            DeviceBackendKind::OpenOcd => {
                let log = openocd_log.as_mut().expect("openocd stderr");
                tokio::select! {
                    ready = wait_ready(log, port) => ready?,
                    _ = &mut stop => return Err(pinara_core::tr!("engine.debug.cancelled_before_connect").into()),
                }
            }
            DeviceBackendKind::PyOcdPack => {
                let mut pipe_buf = ChannelLineReader::new(&mut pyocd_rx);
                tokio::select! {
                    ready = wait_pyocd_lines(&mut pipe_buf, port) => ready?,
                    _ = &mut stop => return Err(pinara_core::tr!("engine.debug.cancelled_before_connect").into()),
                }
            }
            DeviceBackendKind::CubeProgrammerCli => unreachable!(),
        }

        let gdb_args = [
            "--nx",
            "--quiet",
            "--interpreter=mi3",
            "-iex",
            "set auto-load off",
        ]
        .map(str::to_owned);
        let mut child = group
            .spawn(&request.gdb, &gdb_args, cwd)
            .map_err(|e| format!("GDB: {e}"))?;
        let mut gdb_stderr = child.stderr.take().expect("piped stderr");
        tokio::spawn(async move {
            let _ = io::copy(&mut gdb_stderr, &mut io::sink()).await;
        });
        let mut gdb = Gdb::new(
            &mut child,
            request.task_id,
            request.artifact.workspace_root.clone(),
            cwd.to_path_buf(),
        );
        gdb.mi_observer = mi_observer;
        let mut live = LiveRttController::new(tcl_rpc_addr, elf_bytes)
            .with_offline_dwarf_resolver(
                request.gdb.clone(),
                request.artifact.symbol_elf_path().to_path_buf(),
            );
        let result = async {
            let policy_res = match route.backend {
                DeviceBackendKind::OpenOcd => {
                    let log = openocd_log.as_mut().expect("openocd stderr");
                    tokio::select! {
                        res = drive(
                            &mut gdb,
                            &mut live,
                            route.backend,
                            &request.mode,
                            &flash_plan,
                            &program_image,
                            &request.artifact.load_segments,
                            &expected_launch_segments,
                            preflashed_on_pyocd,
                            port,
                            &mut stop,
                            controls,
                        ) => res,
                        reason = server_failure(log) => {
                            gdb.detached = true;
                            Err(reason)
                        },
                    }
                }
                DeviceBackendKind::PyOcdPack => {
                    tokio::select! {
                        res = drive(
                            &mut gdb,
                            &mut live,
                            route.backend,
                            &request.mode,
                            &flash_plan,
                            &program_image,
                            &request.artifact.load_segments,
                            &expected_launch_segments,
                            preflashed_on_pyocd,
                            port,
                            &mut stop,
                            controls,
                        ) => res,
                        reason = pyocd_server_failure(&mut pyocd_rx) => {
                            gdb.detached = true;
                            Err(reason)
                        },
                    }
                }
                DeviceBackendKind::CubeProgrammerCli => unreachable!(),
            };
            live.shutdown_with_rpc(!gdb.detached && route.backend == DeviceBackendKind::OpenOcd)
                .await;
            let policy = policy_res?;
            gdb.live_events = None;
            let _ = events.send(DebugEvent::State(DebugState::Stopping));
            if gdb.target == Some(DebugState::Running) {
                gdb.command("-exec-interrupt", &["--all"], "done").await?;
                gdb.wait_target(DebugState::Halted).await?;
            }
            // Keep hardware comparators clear for both disconnection policies.
            gdb.command("-break-delete", &[], "done").await?;
            match (route.backend, policy) {
                (DeviceBackendKind::OpenOcd, StopPolicy::Resume) => {
                    gdb.disconnect_requested = true;
                    gdb.command("-target-detach", &[], "done").await?;
                }
                (DeviceBackendKind::OpenOcd, StopPolicy::KeepHalted) => {
                    gdb.monitor("set pinara_detach halt").await?;
                    gdb.disconnect_requested = true;
                    gdb.command("-target-disconnect", &[], "done").await?;
                }
                (DeviceBackendKind::PyOcdPack, StopPolicy::Resume) => {
                    // pyOCD server runs with `-O resume_on_disconnect=false`; explicitly resume before disconnect.
                    gdb.monitor("go").await?;
                    gdb.disconnect_requested = true;
                    gdb.command("-target-disconnect", &[], "done").await?;
                }
                (DeviceBackendKind::PyOcdPack, StopPolicy::KeepHalted) => {
                    // pyOCD server runs with `-O resume_on_disconnect=false`; explicitly assert halt before disconnect.
                    gdb.monitor("halt").await?;
                    gdb.disconnect_requested = true;
                    gdb.command("-target-disconnect", &[], "done").await?;
                }
                (DeviceBackendKind::CubeProgrammerCli, _) => unreachable!(),
            }
            gdb.command("-gdb-exit", &[], "exit").await?;
            wait_exit("GDB", &mut child).await?;
            match route.backend {
                DeviceBackendKind::OpenOcd => {
                    wait_exit("OpenOCD", &mut server).await?;
                }
                DeviceBackendKind::PyOcdPack => {
                    wait_exit("pyOCD", &mut server).await?;
                }
                DeviceBackendKind::CubeProgrammerCli => unreachable!(),
            }
            Ok(policy)
        }
        .await;
        if result.is_err() {
            if gdb.detached {
                *failure = DebugState::Disconnected;
            }
            let _ = child.kill().await;
        }
        result
    }
    .await;
    if result.is_err() {
        let _ = server.kill().await;
    }
    result
}

async fn wait_exit(name: &str, child: &mut Child) -> Result<(), String> {
    let status: ExitStatus = timeout(DEADLINE, child.wait())
        .await
        .map_err(|_| pinara_core::tr!("engine.debug.wait_exit_timeout", name = name))?
        .map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(pinara_core::tr!(
            "engine.debug.abnormal_exit",
            name = name,
            status = status
        ))
    }
}

struct ChannelLineReader<'a> {
    rx: &'a mut mpsc::UnboundedReceiver<String>,
}

impl<'a> ChannelLineReader<'a> {
    fn new(rx: &'a mut mpsc::UnboundedReceiver<String>) -> Self {
        Self { rx }
    }
}

async fn wait_pyocd_lines(reader: &mut ChannelLineReader<'_>, port: u16) -> Result<(), String> {
    let port_str = port.to_string();
    timeout(DEADLINE, async {
        let mut last = String::new();
        while let Some(line) = reader.rx.recv().await {
            let lower = line.to_ascii_lowercase();
            if lower.contains(&port_str)
                && (lower.contains("gdb server") || lower.contains("listening on port"))
            {
                return Ok(());
            }
            if !line.trim().is_empty() {
                last = line;
            }
        }
        Err(pinara_core::tr!(
            "engine.debug.pyocd_not_listening",
            last = last
        ))
    })
    .await
    .map_err(|_| pinara_core::tr!("engine.debug.pyocd_listen_timeout").to_owned())?
}

async fn pyocd_server_failure(rx: &mut mpsc::UnboundedReceiver<String>) -> String {
    while let Some(line) = rx.recv().await {
        let lower = line.to_ascii_lowercase();
        if lower.contains("connection lost")
            || lower.contains("transfer error")
            || lower.contains("device disconnected")
        {
            return line;
        }
        tracing::debug!(%line, "pyOCD");
    }
    pinara_core::tr!("engine.debug.pyocd_exited").into()
}

/// Validates OpenOCD `verify_image` output against all loadable `PT_LOAD` segments (`file_size > 0`),
/// requiring explicit `"verified <N> bytes"` evidence from OpenOCD and mapping any `diff ... address 0x...`
/// failure or partial byte count back to the failing segment (D2-02 / P2-7).
pub fn verify_multi_segment_openocd_report(
    ok: bool,
    error_msg: Option<&str>,
    monitor_output: &str,
    segments: &[ElfLoadSegment],
) -> Result<(), String> {
    let expected_override = {
        let sum: u64 = segments
            .iter()
            .filter(|s| s.has_loadable_bytes())
            .map(|s| s.file_size)
            .sum();
        (sum > 0).then_some(sum)
    };
    verify_openocd_report_with_expected_bytes(
        ok,
        error_msg,
        monitor_output,
        segments,
        expected_override,
    )
}

fn verify_openocd_report_with_expected_bytes(
    ok: bool,
    error_msg: Option<&str>,
    monitor_output: &str,
    segments: &[ElfLoadSegment],
    expected_bytes_override: Option<u64>,
) -> Result<(), String> {
    let loadable: Vec<&ElfLoadSegment> =
        segments.iter().filter(|s| s.has_loadable_bytes()).collect();
    let combined = match error_msg {
        Some(err) if !err.is_empty() => format!("{monitor_output}\n{err}"),
        _ => monitor_output.to_owned(),
    };

    if !ok
        || combined.to_ascii_lowercase().contains("checksum mismatch")
        || extract_openocd_diff_address(&combined).is_some()
    {
        if let Some(bad_addr) = extract_openocd_diff_address(&combined)
            && let Some(seg) = loadable
                .iter()
                .find(|s| bad_addr >= s.paddr && bad_addr < s.load_end_address())
        {
            return Err(pinara_core::tr!(
                "engine.debug.segment_verify_mismatch",
                index = seg.index,
                addr = seg.paddr,
                size = seg.file_size,
                detail = combined.trim()
            ));
        }
        let reason = error_msg.unwrap_or_else(|| combined.trim());
        return Err(pinara_core::tr!(
            "engine.debug.flash_verify_failed",
            err = reason
        ));
    }

    // P2-7: Never accept an empty `^done` MI reply without OpenOCD's `"verified <N> bytes"` evidence.
    let Some(verified_bytes) = extract_openocd_verified_bytes(&combined) else {
        return Err(pinara_core::tr!("engine.debug.verify_missing_evidence").into());
    };
    if verified_bytes == 0 {
        return Err(pinara_core::tr!("engine.debug.verify_missing_evidence").into());
    }

    if let Some(expected_bytes) = expected_bytes_override
        && verified_bytes != expected_bytes
    {
        if let Some(tail_seg) = loadable.last() {
            return Err(pinara_core::tr!(
                "engine.debug.segment_verify_mismatch",
                index = tail_seg.index,
                addr = tail_seg.paddr,
                size = tail_seg.file_size,
                detail = format!(
                    "verified {verified_bytes} B != expected {expected_bytes} B across {} load segments",
                    loadable.len()
                )
            ));
        }
        return Err(pinara_core::tr!(
            "engine.debug.flash_verify_failed",
            err = format!("verified {verified_bytes} B != expected {expected_bytes} B")
        ));
    }

    Ok(())
}

fn extract_openocd_diff_address(text: &str) -> Option<u64> {
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        if let Some(pos) = lower.find("address 0x") {
            let hex_part = &lower[pos + "address 0x".len()..];
            let digits: String = hex_part
                .chars()
                .take_while(|c| c.is_ascii_hexdigit())
                .collect();
            if !digits.is_empty()
                && let Ok(addr) = u64::from_str_radix(&digits, 16)
            {
                return Some(addr);
            }
        }
    }
    None
}

fn extract_openocd_verified_bytes(text: &str) -> Option<u64> {
    for line in text.lines() {
        let lower = line.trim().to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("verified ")
            && let Some(num_tok) = rest.split_whitespace().next()
            && rest.contains(" bytes")
            && let Ok(bytes) = num_tok.parse::<u64>()
        {
            return Some(bytes);
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
async fn drive(
    gdb: &mut Gdb,
    live: &mut LiveRttController,
    backend: DeviceBackendKind,
    mode: &DebugMode,
    flash_plan: &OpenOcdDebugFlashPlan,
    program_image: &ProgramImageRef<'_>,
    load_segments: &[ElfLoadSegment],
    expected_launch_segments: &[ProgramMemorySegment],
    preflashed_on_pyocd: bool,
    port: u16,
    stop: &mut oneshot::Receiver<StopPolicy>,
    controls: &mut DebugControls,
) -> Result<StopPolicy, String> {
    let events = &controls.events;
    gdb.command("-gdb-set", &["mi-async", "on"], "done").await?;
    for args in [
        &["may-call-functions", "off"][..],
        &["print", "elements", "16"],
        &["print", "max-depth", "2"],
    ] {
        gdb.command("-gdb-set", args, "done").await?;
    }
    // Always load DWARF symbols from the immutable symbol ELF/AXF snapshot (§5.2),
    // using cwd-relativized / host-ACP bytes so Chinese Windows paths work reliably in GDB MI3.
    let sym_arg =
        super::gdb_mi::encode_mi_host_path_arg(Path::new(&flash_plan.symbol_elf_path), None);
    gdb.command_bytes("-file-exec-and-symbols", &[&sym_arg], "done")
        .await?;
    gdb.command(
        "-target-select",
        &["remote", &format!("127.0.0.1:{port}")],
        "connected",
    )
    .await?;
    gdb.wait_target(DebugState::Halted).await?;
    if let Some(policy) = requested_stop(stop) {
        return Ok(policy);
    }
    let mut ready = DebugState::Halted;
    if matches!(mode, DebugMode::Launch { .. }) {
        match backend {
            DeviceBackendKind::OpenOcd => {
                gdb.monitor("reset halt").await?;
                let _ = events.send(DebugEvent::State(DebugState::Programming));
                // GDB section downloads can omit armlink PT_LOAD padding that verify_image checks.
                let write_cmd = flash_plan.monitor_write_command.as_deref().ok_or_else(|| {
                    pinara_core::tr!(
                        "engine.debug.flash_write_failed",
                        err = "missing OpenOCD write command"
                    )
                })?;
                gdb.monitor(write_cmd)
                    .await
                    .map_err(|e| pinara_core::tr!("engine.debug.flash_write_failed", err = e))?;

                let _ = events.send(DebugEvent::State(DebugState::Verifying));
                let segs_for_check: &[ElfLoadSegment] = if !program_image.is_separate_from_symbols
                    && program_image.format == ProgramImageFormat::Elf
                {
                    load_segments
                } else {
                    &[]
                };
                let expected_total_bytes: Option<u64> = {
                    let sum: u64 = expected_launch_segments
                        .iter()
                        .map(|s| s.bytes.len() as u64)
                        .sum();
                    (sum > 0).then_some(sum)
                };
                match gdb
                    .monitor_with_output(&flash_plan.monitor_verify_command)
                    .await
                {
                    Ok(out) => {
                        verify_openocd_report_with_expected_bytes(
                            true,
                            None,
                            &out,
                            segs_for_check,
                            expected_total_bytes,
                        )?;
                    }
                    Err((err, out)) => {
                        verify_openocd_report_with_expected_bytes(
                            false,
                            Some(&err),
                            &out,
                            segs_for_check,
                            expected_total_bytes,
                        )?;
                    }
                }
                let _ = events.send(DebugEvent::State(DebugState::Verified));
                gdb.monitor("reset halt").await?;
            }
            DeviceBackendKind::PyOcdPack => {
                if !preflashed_on_pyocd {
                    let _ = events.send(DebugEvent::State(DebugState::Programming));
                    gdb.command("-target-download", &[], "done").await?;
                }
                if let Some(policy) = requested_stop(stop) {
                    return Ok(policy);
                }
                let _ = events.send(DebugEvent::State(DebugState::Verifying));
                // P1-4: Read back EVERY programmed memory segment (whether ELF, separate .bin, or
                // separate .hex) over GDB MI and compare byte-for-byte BEFORE emitting `Verified`.
                if expected_launch_segments.is_empty() {
                    return Err(pinara_core::tr!("engine.debug.verify_missing_evidence").into());
                }
                for (seg_idx, seg) in expected_launch_segments.iter().enumerate() {
                    if let Some(policy) = requested_stop(stop) {
                        return Ok(policy);
                    }
                    let actual = gdb
                        .read_memory_bytes(seg.address, seg.bytes.len())
                        .await
                        .map_err(|err| {
                            pinara_core::tr!("engine.debug.flash_verify_failed", err = err)
                        })?;
                    if actual.len() != seg.bytes.len() {
                        return Err(pinara_core::tr!(
                            "engine.debug.flash_verify_failed",
                            err = format!(
                                "segment #{seg_idx} @ 0x{:08X}: readback {} B != expected {} B",
                                seg.address,
                                actual.len(),
                                seg.bytes.len()
                            )
                        ));
                    }
                    if let Some((off, (&got, &exp))) = actual
                        .iter()
                        .zip(seg.bytes.iter())
                        .enumerate()
                        .find(|(_, (a, b))| a != b)
                    {
                        return Err(pinara_core::tr!(
                            "engine.debug.flash_verify_failed",
                            err = format!(
                                "segment #{seg_idx} mismatch at 0x{:08X}: read 0x{got:02X} != expected 0x{exp:02X}",
                                seg.address + off as u64
                            )
                        ));
                    }
                }
                let _ = events.send(DebugEvent::State(DebugState::Verified));
                gdb.monitor("reset halt")
                    .await
                    .map_err(|err| pinara_core::tr!("engine.debug.reset_halt_failed", err = err))?;
            }
            DeviceBackendKind::CubeProgrammerCli => unreachable!(),
        }
        if let Some(policy) = requested_stop(stop) {
            return Ok(policy);
        }
    }
    gdb.command("-gdb-set", &["breakpoint", "always-inserted", "on"], "done")
        .await?;
    for requested in controls.initial.drain(..) {
        if let Some(policy) = requested_stop(stop) {
            return Ok(policy);
        }
        gdb.apply(
            DebugCommand::Breakpoint(BreakpointCommand {
                requested,
                edit: BreakpointEdit::Bind,
                number: None,
            }),
            events,
        )
        .await?;
    }
    if let DebugMode::Launch { stop_at } = mode {
        if let Some(symbol) = stop_at {
            let reply = gdb.insert_breakpoint(&["-t", "--", symbol]).await?;
            if reply.class != "done" {
                let reason = super::transport::error_message(reply);
                let frame = gdb.request("-stack-info-frame", &[]).await?;
                let source = match super::control::tuple(&frame.fields, "frame") {
                    Some(f) => gdb.resolve_source_line(f).await,
                    None => None,
                };
                gdb.stop_frame = Some((reason, source));
                ready = DebugState::EntryUnavailable;
            } else {
                let bkpt_num = super::control::tuple(&reply.fields, "bkpt")
                    .and_then(|fields| super::control::field_text(fields, "number"));
                gdb.pending_entry_stop = Some((bkpt_num, symbol.clone()));
            }
        }
        if ready != DebugState::EntryUnavailable {
            gdb.target = None;
            gdb.command("-exec-continue", &[], "running").await?;
            // An entry breakpoint can hit before the command waiter is polled.
            if gdb.target.is_none() {
                gdb.wait_target(DebugState::Running).await?;
            }
            ready = gdb.target.expect("observed exec event");
        }
    }
    let _ = events.send(DebugEvent::State(ready));
    gdb.publish_frame(events);
    if gdb.entry_reached {
        gdb.entry_reached = false;
        let _ = events.send(DebugEvent::EntryReached);
    }
    gdb.live_events = Some(events.clone());
    run_command_and_live_loop(gdb, live, stop, &mut controls.commands, events).await
}

pub(crate) async fn run_command_and_live_loop(
    gdb: &mut Gdb,
    live: &mut LiveRttController,
    stop: &mut oneshot::Receiver<StopPolicy>,
    commands: &mut mpsc::UnboundedReceiver<DebugCommand>,
    events: &mpsc::UnboundedSender<DebugEvent>,
) -> Result<StopPolicy, String> {
    loop {
        if gdb.detached {
            return Err(pinara_core::tr!("engine.debug.gdb_target_disconnected").into());
        }
        if let Some(policy) = requested_stop(stop) {
            return Ok(policy);
        }
        let next_live = live.next_deadline();
        tokio::select! {
            biased;
            value = &mut *stop => return Ok(value.unwrap_or(StopPolicy::Resume)),
            record = gdb.read() => { record?; },
            Some(exit) = live.recv_worker_exit() => {
                live.handle_rtt_worker_exit(exit, events).await;
            },
            Some(cmd) = commands.recv() => {
                if let Some(policy) = gdb.apply_with_live(cmd, Some(live), Some(stop), events).await? {
                    return Ok(policy);
                }
            },
            () = async {
                if let Some(deadline) = next_live {
                    tokio::time::sleep_until(deadline).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                live.sample_tick(gdb.target == Some(DebugState::Running), events).await;
            }
        }
    }
}

pub(crate) fn requested_stop(stop: &mut oneshot::Receiver<StopPolicy>) -> Option<StopPolicy> {
    match stop.try_recv() {
        Ok(policy) => Some(policy),
        Err(oneshot::error::TryRecvError::Closed) => Some(StopPolicy::Resume),
        Err(oneshot::error::TryRecvError::Empty) => None,
    }
}
