use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use pinara_core::{
    BuildArtifact, DEFAULT_FLASH_LOG_TAIL_LINES, DeviceBackendKind, DeviceBackendPreference,
    DeviceBackendRouter, DeviceOperationKind, FLASH_RECORD_SCHEMA_VERSION, FlashFailureKind,
    FlashOptions, FlashRecord, FlashStage, FlashStatus, FlashStepOutcome, ObservedStLinkTarget,
    OutputLimits, ParsedCubeProgrammerOutput, ParsedOpenOcdOutput, PinaraError, ProbeIdentity,
    ProbeSelector, ProcessExitStatus, ProcessOutputChunk, ProcessRequest, StLinkMaintenanceAction,
    StLinkMaintenanceConfirmation, SupportTier, TargetChipSpec, TaskId, TimeoutPolicy,
    WorkspaceEpoch, WorkspaceId, build_cube_programmer_flash_plan,
    build_cube_programmer_maintenance_plan, build_pyocd_flash_plan, build_pyocd_probe_list_args,
    build_pyocd_readback_plan, build_pyocd_reset_plan, classify_cube_programmer_failure,
    classify_pyocd_failure, extract_program_image_segments_from_bytes,
    parse_cube_programmer_output, parse_pyocd_output, parse_pyocd_probe_uids,
    stm32_device_ids_match, strip_windows_verbatim_prefix, validate_artifact_for_write_backend,
    validate_observed_stlink_target_for_chip, verify_pyocd_exact_probe_uid,
};
use tokio::sync::mpsc;

use super::device_lock::{DeviceLease, DeviceLockRegistry};
use super::openocd::{
    FlashEvent, FlashLogBatch, FlashRequest, FlashRunOutcome, MAX_OPENOCD_STREAM_BYTES,
    combine_process_output, emit_stage, forward_openocd_logs_and_stages, next_flash_record_id,
    persist_flash_record, run_openocd_flash_pipeline_with_binding, tail_lines,
    verify_artifact_snapshot,
};
use crate::persistence::{ArtifactPin, ArtifactStore, FlashRecordStore, current_unix_ms};
use crate::process::{CancelToken, ProcessRunner};

static PYOCD_READBACK_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDirCleanup(PathBuf);

impl Drop for TempDirCleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Unified routed flash request capable of dispatching to OpenOCD, STM32CubeProgrammer CLI, or pyOCD (§5.1).
#[derive(Debug, Clone)]
pub struct RoutedFlashRequest {
    pub task_id: TaskId,
    pub workspace_id: WorkspaceId,
    pub workspace_epoch: WorkspaceEpoch,
    pub workspace_root: PathBuf,
    pub artifact: BuildArtifact,
    pub chip: TargetChipSpec,
    pub probe_selector: ProbeSelector,
    pub backend_preference: DeviceBackendPreference,
    pub openocd_executable: Option<PathBuf>,
    pub openocd_scripts_dir: Option<PathBuf>,
    pub cube_programmer_executable: Option<PathBuf>,
    pub pyocd_executable: Option<PathBuf>,
    pub extra_search_dirs: Vec<PathBuf>,
    pub options: FlashOptions,
}

/// Routes a flash operation via `DeviceBackendRouter` and executes the single chosen backend.
///
/// Strictly honors Development Plan v0.2 §5.1: if the routed backend fails at any stage, the error
/// is reported immediately without silently retrying a different backend.
pub async fn run_routed_flash_pipeline(
    request: RoutedFlashRequest,
    device_locks: &DeviceLockRegistry,
    artifact_store: Option<&ArtifactStore>,
    record_store: Option<&FlashRecordStore>,
    cancel: CancelToken,
    event_tx: Option<mpsc::Sender<FlashEvent>>,
    log_tx: Option<mpsc::Sender<FlashLogBatch>>,
) -> FlashRunOutcome {
    let started_at_ms = current_unix_ms();
    let started = Instant::now();

    let route = match DeviceBackendRouter::route(
        &request.chip,
        &request.probe_selector,
        DeviceOperationKind::Flash,
        request.backend_preference,
    ) {
        Ok(route) => route,
        Err(err) => {
            return early_backend_failure(
                &request,
                DeviceBackendKind::OpenOcd,
                request.chip.support_tier_for(
                    request.probe_selector.probe_kind,
                    DeviceBackendKind::OpenOcd,
                ),
                started_at_ms,
                started.elapsed(),
                FlashStatus::Failed,
                FlashFailureKind::TargetPowerOrConfigMismatch,
                err.to_string(),
                PathBuf::new(),
                Vec::new(),
                record_store,
                &event_tx,
            )
            .await;
        }
    };

    match route.backend {
        DeviceBackendKind::OpenOcd => {
            let Some(openocd_executable) = request.openocd_executable.clone() else {
                return early_backend_failure(
                    &request,
                    DeviceBackendKind::OpenOcd,
                    route.support_tier,
                    started_at_ms,
                    started.elapsed(),
                    FlashStatus::Failed,
                    FlashFailureKind::Unknown,
                    pinara_core::tr!("devices.flash.err_detect_openocd").to_string(),
                    PathBuf::new(),
                    Vec::new(),
                    record_store,
                    &event_tx,
                )
                .await;
            };
            run_openocd_flash_pipeline_with_binding(
                FlashRequest {
                    task_id: request.task_id,
                    workspace_id: request.workspace_id,
                    workspace_epoch: request.workspace_epoch,
                    workspace_root: request.workspace_root,
                    artifact: request.artifact,
                    openocd_executable,
                    extra_search_dirs: request.extra_search_dirs,
                    profile: route.device_profile,
                    probe_selector: route.probe,
                    options: request.options,
                },
                Some(route.chip),
                request.openocd_scripts_dir,
                device_locks,
                artifact_store,
                record_store,
                cancel,
                event_tx,
                log_tx,
            )
            .await
        }
        DeviceBackendKind::CubeProgrammerCli => {
            let Some(exe) = request.cube_programmer_executable.clone() else {
                return early_backend_failure(
                    &request,
                    DeviceBackendKind::CubeProgrammerCli,
                    route.support_tier,
                    started_at_ms,
                    started.elapsed(),
                    FlashStatus::Failed,
                    FlashFailureKind::Unknown,
                    pinara_core::tr!("devices.flash.err_detect_cube_programmer").to_string(),
                    PathBuf::new(),
                    Vec::new(),
                    record_store,
                    &event_tx,
                )
                .await;
            };
            run_external_cli_flash_pipeline(
                &request,
                DeviceBackendKind::CubeProgrammerCli,
                route.support_tier,
                exe,
                device_locks,
                artifact_store,
                record_store,
                cancel,
                event_tx,
                log_tx,
            )
            .await
        }
        DeviceBackendKind::PyOcdPack => {
            let Some(exe) = request.pyocd_executable.clone() else {
                return early_backend_failure(
                    &request,
                    DeviceBackendKind::PyOcdPack,
                    route.support_tier,
                    started_at_ms,
                    started.elapsed(),
                    FlashStatus::Failed,
                    FlashFailureKind::Unknown,
                    pinara_core::tr!("devices.flash.err_detect_pyocd").to_string(),
                    PathBuf::new(),
                    Vec::new(),
                    record_store,
                    &event_tx,
                )
                .await;
            };
            run_pyocd_flash_pipeline(
                &request,
                route.support_tier,
                exe,
                device_locks,
                artifact_store,
                record_store,
                cancel,
                event_tx,
                log_tx,
            )
            .await
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_external_cli_flash_pipeline(
    request: &RoutedFlashRequest,
    backend: DeviceBackendKind,
    support_tier: SupportTier,
    executable: PathBuf,
    device_locks: &DeviceLockRegistry,
    artifact_store: Option<&ArtifactStore>,
    record_store: Option<&FlashRecordStore>,
    cancel: CancelToken,
    event_tx: Option<mpsc::Sender<FlashEvent>>,
    log_tx: Option<mpsc::Sender<FlashLogBatch>>,
) -> FlashRunOutcome {
    let started_at_ms = current_unix_ms();
    let started = Instant::now();
    let record_id = next_flash_record_id(started_at_ms, request.task_id);

    let _pin: Option<ArtifactPin> = artifact_store.map(|s| s.pin_artifact(&request.artifact));

    emit_stage(&event_tx, FlashStage::VerifyingArtifact).await;
    if cancel.is_cancelled() {
        return early_backend_failure(
            request,
            backend,
            support_tier,
            started_at_ms,
            started.elapsed(),
            FlashStatus::Cancelled,
            FlashFailureKind::Cancelled,
            pinara_core::tr!("engine.flash.cancelled_before_start").to_string(),
            executable,
            Vec::new(),
            record_store,
            &event_tx,
        )
        .await;
    }

    if request.artifact.source_state.modified_during_build
        && !request.options.allow_modified_during_build
    {
        return early_backend_failure(
            request,
            backend,
            support_tier,
            started_at_ms,
            started.elapsed(),
            FlashStatus::Failed,
            FlashFailureKind::ArtifactIntegrityMismatch,
            pinara_core::tr!("engine.flash.artifact_modified_during_build").to_string(),
            executable,
            Vec::new(),
            record_store,
            &event_tx,
        )
        .await;
    }

    if let Err(msg) = verify_artifact_snapshot(&request.artifact).await {
        return early_backend_failure(
            request,
            backend,
            support_tier,
            started_at_ms,
            started.elapsed(),
            FlashStatus::Failed,
            FlashFailureKind::ArtifactIntegrityMismatch,
            msg,
            executable,
            Vec::new(),
            record_store,
            &event_tx,
        )
        .await;
    }

    let program_image = request.artifact.program_image_ref();
    if let Err(seg_err) =
        validate_artifact_for_write_backend(&request.chip, backend, &request.artifact)
    {
        return early_backend_failure(
            request,
            backend,
            support_tier,
            started_at_ms,
            started.elapsed(),
            FlashStatus::Failed,
            FlashFailureKind::FlashAlgorithmOrTargetMismatch,
            seg_err,
            executable,
            Vec::new(),
            record_store,
            &event_tx,
        )
        .await;
    }

    emit_stage(&event_tx, FlashStage::AcquiringDevice).await;
    let op_label = pinara_core::tr!(
        "engine.flash.op_flash_label",
        target = request
            .artifact
            .target_name
            .as_deref()
            .unwrap_or(&request.artifact.artifact_id),
        profile = request.chip.chip_id
    );
    let _lease = match device_locks.try_acquire(
        &request.probe_selector,
        request.task_id,
        request.workspace_id,
        DeviceOperationKind::Flash,
        op_label,
    ) {
        Ok(lease) => lease,
        Err(PinaraError::DeviceBusy {
            probe_label,
            active_task_id,
            active_operation,
        }) => {
            return early_backend_failure(
                request,
                backend,
                support_tier,
                started_at_ms,
                started.elapsed(),
                FlashStatus::Failed,
                FlashFailureKind::ProbeBusy,
                pinara_core::tr!(
                    "engine.flash.probe_busy_flash",
                    probe = probe_label,
                    task_id = active_task_id,
                    operation = active_operation
                ),
                executable,
                Vec::new(),
                record_store,
                &event_tx,
            )
            .await;
        }
        Err(err) => {
            return early_backend_failure(
                request,
                backend,
                support_tier,
                started_at_ms,
                started.elapsed(),
                FlashStatus::Failed,
                FlashFailureKind::Unknown,
                err.to_string(),
                executable,
                Vec::new(),
                record_store,
                &event_tx,
            )
            .await;
        }
    };

    let mut resolved_chip = request.chip.clone();
    if backend == DeviceBackendKind::CubeProgrammerCli
        && let Some(loader) = &resolved_chip.external_loader
        && !loader.is_file()
        && let Some(file_name) = loader.file_name()
        && let Some(bin_dir) = executable.parent()
    {
        let st_candidate = bin_dir.join("ExternalLoader").join(file_name);
        if st_candidate.is_file() {
            resolved_chip.external_loader = Some(st_candidate);
        }
    }

    let args = match backend {
        DeviceBackendKind::CubeProgrammerCli => build_cube_programmer_flash_plan(
            &resolved_chip,
            &request.probe_selector,
            &program_image,
            &request.options,
        ),
        DeviceBackendKind::PyOcdPack => unreachable!("handled by run_pyocd_flash_pipeline"),
        DeviceBackendKind::OpenOcd => unreachable!("handled by OpenOcd branch"),
    };
    let args = match args {
        Ok(a) => a,
        Err(err) => {
            return early_backend_failure(
                request,
                backend,
                support_tier,
                started_at_ms,
                started.elapsed(),
                FlashStatus::Failed,
                FlashFailureKind::TargetPowerOrConfigMismatch,
                err.to_string(),
                executable,
                Vec::new(),
                record_store,
                &event_tx,
            )
            .await;
        }
    };

    emit_stage(&event_tx, FlashStage::ConnectingProbe).await;
    emit_stage(&event_tx, FlashStage::Programming).await;

    let working_dir = if request.workspace_root.is_dir() {
        strip_windows_verbatim_prefix(&request.workspace_root)
    } else {
        std::env::temp_dir()
    };

    let mut proc_req = ProcessRequest::new(
        request.task_id,
        executable.as_os_str().to_os_string(),
        working_dir,
    );
    proc_req.workspace_id = request.workspace_id;
    proc_req.workspace_epoch = request.workspace_epoch;
    proc_req.args = args.iter().map(OsString::from).collect();
    proc_req.timeout_policy = TimeoutPolicy {
        wall_timeout: Some(Duration::from_secs(request.options.timeout_secs.max(5))),
        kill_grace_period: Duration::from_millis(1500),
    };
    proc_req.output_limits = OutputLimits {
        max_stdout_bytes: MAX_OPENOCD_STREAM_BYTES,
        max_stderr_bytes: MAX_OPENOCD_STREAM_BYTES,
    };

    let (chunk_tx, chunk_rx) = mpsc::channel::<ProcessOutputChunk>(256);
    let log_forwarder = tokio::spawn(forward_openocd_logs_and_stages(
        chunk_rx,
        event_tx.clone(),
        log_tx,
    ));
    let proc_result = ProcessRunner::new()
        .run(proc_req, cancel, Some(chunk_tx))
        .await;
    let dropped_log_chunks = log_forwarder.await.unwrap_or(0);
    let combined = combine_process_output(&proc_result);
    let (backend_log_tail, backend_log_truncated) =
        tail_lines(&combined, DEFAULT_FLASH_LOG_TAIL_LINES);

    let (
        status,
        failure_kind,
        failure_message,
        program_outcome,
        verify_outcome,
        reset_outcome,
        fw_ver,
        voltage_v,
        device_id,
        flash_kib,
    ) = evaluate_external_cli_flash_result(
        backend,
        &proc_result.status,
        &combined,
        &request.options,
    );

    emit_stage(&event_tx, FlashStage::RecordingResult).await;
    let profile = request
        .chip
        .to_device_profile(request.probe_selector.probe_kind, backend);
    let record = FlashRecord {
        schema_version: FLASH_RECORD_SCHEMA_VERSION,
        record_id,
        task_id: request.task_id.0,
        workspace_root: strip_windows_verbatim_prefix(&request.workspace_root),
        artifact_id: request.artifact.artifact_id.clone(),
        snapshot_elf_path: strip_windows_verbatim_prefix(&request.artifact.snapshot_elf_path),
        elf_sha256: request.artifact.elf_sha256.clone(),
        elf_byte_len: request.artifact.elf_byte_len,
        profile_id: profile.id,
        profile_display_name: profile.display_name,
        support_tier,
        probe_identity: ProbeIdentity {
            probe_kind: request.probe_selector.probe_kind,
            requested_serial: request.probe_selector.normalized_serial(),
            firmware_version: fw_ver,
            vid_pid: None,
        },
        openocd_path: strip_windows_verbatim_prefix(&executable),
        openocd_args: args,
        backend_kind: backend,
        chip_id: Some(request.chip.chip_id.clone()),
        program_image_path: program_image
            .is_separate_from_symbols
            .then(|| strip_windows_verbatim_prefix(program_image.path)),
        program_image_sha256: program_image
            .is_separate_from_symbols
            .then(|| program_image.sha256.to_owned()),
        program_image_byte_len: program_image
            .is_separate_from_symbols
            .then_some(program_image.byte_len),
        program_image_format: program_image
            .is_separate_from_symbols
            .then_some(program_image.format),
        program_image_base_address: program_image
            .is_separate_from_symbols
            .then_some(program_image.base_address)
            .flatten(),
        started_at_ms,
        finished_at_ms: current_unix_ms(),
        duration_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
        status,
        failure_kind,
        failure_message,
        program_outcome,
        verify_outcome,
        reset_outcome,
        observed_voltage_v: voltage_v,
        observed_device_id: device_id,
        observed_flash_size_kib: flash_kib,
        backend_log_tail,
        backend_log_truncated,
    };

    let (record_persisted_path, record_persist_warning) =
        persist_flash_record(record_store, &record).await;
    emit_stage(&event_tx, FlashStage::Finished).await;

    let outcome = FlashRunOutcome {
        workspace_id: request.workspace_id,
        workspace_epoch: request.workspace_epoch,
        record,
        parsed_output: ParsedOpenOcdOutput::default(),
        process_result: Some(proc_result),
        dropped_log_chunks,
        record_persisted_path,
        record_persist_warning,
    };
    if let Some(tx) = &event_tx {
        let _ = tx
            .send(FlashEvent::Finished(Box::new(outcome.clone())))
            .await;
    }
    outcome
}

#[allow(clippy::type_complexity)]
fn evaluate_external_cli_flash_result(
    backend: DeviceBackendKind,
    exit_status: &ProcessExitStatus,
    combined: &str,
    options: &FlashOptions,
) -> (
    FlashStatus,
    Option<FlashFailureKind>,
    Option<String>,
    FlashStepOutcome,
    FlashStepOutcome,
    FlashStepOutcome,
    Option<String>,
    Option<f32>,
    Option<String>,
    Option<u32>,
) {
    let backend_name = backend.label();
    let skip_or_not = |enabled: bool| {
        if enabled {
            FlashStepOutcome::NotAttempted
        } else {
            FlashStepOutcome::Skipped
        }
    };

    match exit_status {
        ProcessExitStatus::Cancelled => {
            return (
                FlashStatus::Cancelled,
                Some(FlashFailureKind::Cancelled),
                Some(pinara_core::tr!(
                    "engine.flash.backend_cancelled_terminated",
                    backend = backend_name
                )),
                FlashStepOutcome::Failed,
                skip_or_not(options.verify),
                skip_or_not(options.reset_and_run),
                None,
                None,
                None,
                None,
            );
        }
        ProcessExitStatus::TimedOut => {
            return (
                FlashStatus::TimedOut,
                Some(FlashFailureKind::TimedOut),
                Some(pinara_core::tr!(
                    "engine.flash.backend_timeout_terminated",
                    backend = backend_name,
                    secs = options.timeout_secs
                )),
                FlashStepOutcome::Failed,
                skip_or_not(options.verify),
                skip_or_not(options.reset_and_run),
                None,
                None,
                None,
                None,
            );
        }
        ProcessExitStatus::SpawnFailed(err) => {
            return (
                FlashStatus::Failed,
                Some(FlashFailureKind::Unknown),
                Some(pinara_core::tr!(
                    "engine.flash.backend_exec_spawn_failed",
                    backend = backend_name,
                    err = err
                )),
                FlashStepOutcome::NotAttempted,
                skip_or_not(options.verify),
                skip_or_not(options.reset_and_run),
                None,
                None,
                None,
                None,
            );
        }
        ProcessExitStatus::Terminated => {
            return (
                FlashStatus::Failed,
                Some(FlashFailureKind::Unknown),
                Some(pinara_core::tr!(
                    "engine.flash.backend_terminated",
                    backend = backend_name
                )),
                FlashStepOutcome::Failed,
                skip_or_not(options.verify),
                skip_or_not(options.reset_and_run),
                None,
                None,
                None,
                None,
            );
        }
        ProcessExitStatus::Exited(0) => {}
        ProcessExitStatus::Exited(code) => {
            let kind = match backend {
                DeviceBackendKind::CubeProgrammerCli => classify_cube_programmer_failure(combined),
                DeviceBackendKind::PyOcdPack => classify_pyocd_failure(combined),
                DeviceBackendKind::OpenOcd => FlashFailureKind::Unknown,
            };
            return (
                FlashStatus::Failed,
                Some(kind),
                Some(pinara_core::tr!(
                    "engine.flash.backend_exit_code_no_retry",
                    backend = backend_name,
                    kind = kind.label(),
                    code = code
                )),
                FlashStepOutcome::Failed,
                skip_or_not(options.verify),
                skip_or_not(options.reset_and_run),
                None,
                None,
                None,
                None,
            );
        }
    }

    match backend {
        DeviceBackendKind::CubeProgrammerCli => {
            let parsed = parse_cube_programmer_output(combined);
            if !parsed.download_complete {
                return (
                    FlashStatus::Failed,
                    Some(FlashFailureKind::ProgramWriteFailed),
                    Some(
                        pinara_core::tr!("engine.flash.cube_missing_download_confirmed")
                            .to_string(),
                    ),
                    FlashStepOutcome::Failed,
                    skip_or_not(options.verify),
                    skip_or_not(options.reset_and_run),
                    parsed.probe_firmware,
                    parsed.target_voltage_v,
                    parsed.device_id,
                    parsed.flash_size_kib,
                );
            }
            if options.verify && !parsed.verified_ok {
                return (
                    FlashStatus::Failed,
                    Some(FlashFailureKind::VerifyFailed),
                    Some(
                        pinara_core::tr!("engine.flash.cube_missing_verify_confirmed").to_string(),
                    ),
                    FlashStepOutcome::Succeeded,
                    FlashStepOutcome::Failed,
                    skip_or_not(options.reset_and_run),
                    parsed.probe_firmware,
                    parsed.target_voltage_v,
                    parsed.device_id,
                    parsed.flash_size_kib,
                );
            }
            if options.reset_and_run && !parsed.reset_triggered {
                return (
                    FlashStatus::Failed,
                    Some(FlashFailureKind::ResetFailed),
                    Some(pinara_core::tr!("engine.flash.cube_missing_reset_confirmed").to_string()),
                    FlashStepOutcome::Succeeded,
                    if options.verify {
                        FlashStepOutcome::Succeeded
                    } else {
                        FlashStepOutcome::Skipped
                    },
                    FlashStepOutcome::Failed,
                    parsed.probe_firmware,
                    parsed.target_voltage_v,
                    parsed.device_id,
                    parsed.flash_size_kib,
                );
            }
            (
                FlashStatus::Succeeded,
                None,
                None,
                FlashStepOutcome::Succeeded,
                if options.verify {
                    FlashStepOutcome::Succeeded
                } else {
                    FlashStepOutcome::Skipped
                },
                if options.reset_and_run {
                    FlashStepOutcome::Succeeded
                } else {
                    FlashStepOutcome::Skipped
                },
                parsed.probe_firmware,
                parsed.target_voltage_v,
                parsed.device_id,
                parsed.flash_size_kib,
            )
        }
        DeviceBackendKind::PyOcdPack | DeviceBackendKind::OpenOcd => unreachable!(),
    }
}

/// Queries `pyocd json --probes --no-config` and resolves the single exact probe UID matching `selector`
/// so `pyocd -u` can never silently fall back to a substring-matching sibling probe.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn resolve_exact_pyocd_probe_uid(
    task_id: TaskId,
    workspace_id: WorkspaceId,
    workspace_epoch: WorkspaceEpoch,
    pyocd_executable: &Path,
    working_dir: &Path,
    selector: &ProbeSelector,
    timeout_secs: u64,
    cancel: CancelToken,
) -> Result<String, (FlashStatus, FlashFailureKind, String)> {
    let args = build_pyocd_probe_list_args();
    let mut req = ProcessRequest::new(
        task_id,
        pyocd_executable.as_os_str().to_os_string(),
        working_dir.to_path_buf(),
    );
    req.workspace_id = workspace_id;
    req.workspace_epoch = workspace_epoch;
    req.args = args.iter().map(OsString::from).collect();
    req.timeout_policy = TimeoutPolicy {
        wall_timeout: Some(Duration::from_secs(timeout_secs.clamp(5, 20))),
        kill_grace_period: Duration::from_millis(1500),
    };
    req.output_limits = OutputLimits {
        max_stdout_bytes: 512 * 1024,
        max_stderr_bytes: 512 * 1024,
    };

    let res = ProcessRunner::new().run(req, cancel, None).await;
    let combined = combine_process_output(&res);
    match res.status {
        ProcessExitStatus::Cancelled => Err((
            FlashStatus::Cancelled,
            FlashFailureKind::Cancelled,
            pinara_core::tr!(
                "engine.flash.backend_cancelled_terminated",
                backend = DeviceBackendKind::PyOcdPack.label()
            ),
        )),
        ProcessExitStatus::TimedOut => Err((
            FlashStatus::TimedOut,
            FlashFailureKind::TimedOut,
            pinara_core::tr!(
                "engine.flash.backend_timeout_terminated",
                backend = DeviceBackendKind::PyOcdPack.label(),
                secs = timeout_secs.clamp(5, 20)
            ),
        )),
        ProcessExitStatus::SpawnFailed(err) => Err((
            FlashStatus::Failed,
            FlashFailureKind::Unknown,
            pinara_core::tr!(
                "engine.flash.backend_exec_spawn_failed",
                backend = DeviceBackendKind::PyOcdPack.label(),
                err = err
            ),
        )),
        ProcessExitStatus::Terminated => Err((
            FlashStatus::Failed,
            FlashFailureKind::Unknown,
            pinara_core::tr!(
                "engine.flash.backend_terminated",
                backend = DeviceBackendKind::PyOcdPack.label()
            ),
        )),
        ProcessExitStatus::Exited(0) => {
            let uids = parse_pyocd_probe_uids(res.stdout_lossy().as_ref())
                .or_else(|_| parse_pyocd_probe_uids(&combined))
                .map_err(|err| (FlashStatus::Failed, FlashFailureKind::ProbeNotFound, err))?;
            verify_pyocd_exact_probe_uid(&uids, selector)
                .map_err(|err| (FlashStatus::Failed, FlashFailureKind::ProbeNotFound, err))
        }
        ProcessExitStatus::Exited(code) => {
            let kind = classify_pyocd_failure(&combined);
            Err((
                FlashStatus::Failed,
                kind,
                pinara_core::tr!(
                    "engine.flash.backend_exit_code_no_retry",
                    backend = DeviceBackendKind::PyOcdPack.label(),
                    kind = kind.label(),
                    code = code
                ),
            ))
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_pyocd_flash_pipeline(
    request: &RoutedFlashRequest,
    support_tier: SupportTier,
    executable: PathBuf,
    device_locks: &DeviceLockRegistry,
    artifact_store: Option<&ArtifactStore>,
    record_store: Option<&FlashRecordStore>,
    cancel: CancelToken,
    event_tx: Option<mpsc::Sender<FlashEvent>>,
    log_tx: Option<mpsc::Sender<FlashLogBatch>>,
) -> FlashRunOutcome {
    let backend = DeviceBackendKind::PyOcdPack;
    let started_at_ms = current_unix_ms();
    let started = Instant::now();
    let record_id = next_flash_record_id(started_at_ms, request.task_id);

    let _pin = artifact_store.map(|s| s.pin_artifact(&request.artifact));

    emit_stage(&event_tx, FlashStage::VerifyingArtifact).await;
    if cancel.is_cancelled() {
        return early_backend_failure(
            request,
            backend,
            support_tier,
            started_at_ms,
            started.elapsed(),
            FlashStatus::Cancelled,
            FlashFailureKind::Cancelled,
            pinara_core::tr!("engine.flash.cancelled_before_start").to_string(),
            executable,
            Vec::new(),
            record_store,
            &event_tx,
        )
        .await;
    }

    if request.artifact.source_state.modified_during_build
        && !request.options.allow_modified_during_build
    {
        return early_backend_failure(
            request,
            backend,
            support_tier,
            started_at_ms,
            started.elapsed(),
            FlashStatus::Failed,
            FlashFailureKind::ArtifactIntegrityMismatch,
            pinara_core::tr!("engine.flash.artifact_modified_during_build").to_string(),
            executable,
            Vec::new(),
            record_store,
            &event_tx,
        )
        .await;
    }

    if let Err(msg) = verify_artifact_snapshot(&request.artifact).await {
        return early_backend_failure(
            request,
            backend,
            support_tier,
            started_at_ms,
            started.elapsed(),
            FlashStatus::Failed,
            FlashFailureKind::ArtifactIntegrityMismatch,
            msg,
            executable,
            Vec::new(),
            record_store,
            &event_tx,
        )
        .await;
    }

    if let Err(seg_err) =
        validate_artifact_for_write_backend(&request.chip, backend, &request.artifact)
    {
        return early_backend_failure(
            request,
            backend,
            support_tier,
            started_at_ms,
            started.elapsed(),
            FlashStatus::Failed,
            FlashFailureKind::FlashAlgorithmOrTargetMismatch,
            seg_err,
            executable,
            Vec::new(),
            record_store,
            &event_tx,
        )
        .await;
    }

    let program_image = request.artifact.program_image_ref();
    let expected_segments = match tokio::fs::read(program_image.path).await {
        Ok(bytes) => match extract_program_image_segments_from_bytes(
            program_image.format,
            program_image.base_address,
            &bytes,
        ) {
            Ok(segs) => segs,
            Err(err) => {
                return early_backend_failure(
                    request,
                    backend,
                    support_tier,
                    started_at_ms,
                    started.elapsed(),
                    FlashStatus::Failed,
                    FlashFailureKind::ArtifactIntegrityMismatch,
                    err,
                    executable,
                    Vec::new(),
                    record_store,
                    &event_tx,
                )
                .await;
            }
        },
        Err(err) => {
            return early_backend_failure(
                request,
                backend,
                support_tier,
                started_at_ms,
                started.elapsed(),
                FlashStatus::Failed,
                FlashFailureKind::ArtifactIntegrityMismatch,
                err.to_string(),
                executable,
                Vec::new(),
                record_store,
                &event_tx,
            )
            .await;
        }
    };

    emit_stage(&event_tx, FlashStage::AcquiringDevice).await;
    let op_label = pinara_core::tr!(
        "engine.flash.op_flash_label",
        target = request
            .artifact
            .target_name
            .as_deref()
            .unwrap_or(&request.artifact.artifact_id),
        profile = request.chip.chip_id
    );
    let _lease = match device_locks.try_acquire(
        &request.probe_selector,
        request.task_id,
        request.workspace_id,
        DeviceOperationKind::Flash,
        op_label,
    ) {
        Ok(lease) => lease,
        Err(PinaraError::DeviceBusy {
            probe_label,
            active_task_id,
            active_operation,
        }) => {
            return early_backend_failure(
                request,
                backend,
                support_tier,
                started_at_ms,
                started.elapsed(),
                FlashStatus::Failed,
                FlashFailureKind::ProbeBusy,
                pinara_core::tr!(
                    "engine.flash.probe_busy_flash",
                    probe = probe_label,
                    task_id = active_task_id,
                    operation = active_operation
                ),
                executable,
                Vec::new(),
                record_store,
                &event_tx,
            )
            .await;
        }
        Err(err) => {
            return early_backend_failure(
                request,
                backend,
                support_tier,
                started_at_ms,
                started.elapsed(),
                FlashStatus::Failed,
                FlashFailureKind::Unknown,
                err.to_string(),
                executable,
                Vec::new(),
                record_store,
                &event_tx,
            )
            .await;
        }
    };

    let working_dir = if request.workspace_root.is_dir() {
        strip_windows_verbatim_prefix(&request.workspace_root)
    } else {
        std::env::temp_dir()
    };

    // Step 1: Verify connected probe UID with exact equality before running `pyocd -u`.
    emit_stage(&event_tx, FlashStage::ConnectingProbe).await;
    let exact_uid = match resolve_exact_pyocd_probe_uid(
        request.task_id,
        request.workspace_id,
        request.workspace_epoch,
        &executable,
        &working_dir,
        &request.probe_selector,
        request.options.timeout_secs,
        cancel.clone(),
    )
    .await
    {
        Ok(uid) => uid,
        Err((status, kind, msg)) => {
            return early_backend_failure(
                request,
                backend,
                support_tier,
                started_at_ms,
                started.elapsed(),
                status,
                kind,
                msg,
                executable,
                build_pyocd_probe_list_args(),
                record_store,
                &event_tx,
            )
            .await;
        }
    };
    let exact_selector = ProbeSelector::with_serial(request.probe_selector.probe_kind, &exact_uid);

    // Step 2: Program image with `--no-reset` so target does not run unverified code or reset when disabled.
    let write_options = FlashOptions {
        reset_and_run: false,
        ..request.options.clone()
    };
    let flash_args = match build_pyocd_flash_plan(
        &request.chip,
        &exact_selector,
        &program_image,
        &write_options,
    ) {
        Ok(args) => args,
        Err(err) => {
            return early_backend_failure(
                request,
                backend,
                support_tier,
                started_at_ms,
                started.elapsed(),
                FlashStatus::Failed,
                FlashFailureKind::TargetPowerOrConfigMismatch,
                err.to_string(),
                executable,
                Vec::new(),
                record_store,
                &event_tx,
            )
            .await;
        }
    };

    emit_stage(&event_tx, FlashStage::Programming).await;
    let timeout_secs = request.options.timeout_secs.max(5);
    let mut proc_req = ProcessRequest::new(
        request.task_id,
        executable.as_os_str().to_os_string(),
        working_dir.clone(),
    );
    proc_req.workspace_id = request.workspace_id;
    proc_req.workspace_epoch = request.workspace_epoch;
    proc_req.args = flash_args.iter().map(OsString::from).collect();
    proc_req.timeout_policy = TimeoutPolicy {
        wall_timeout: Some(Duration::from_secs(timeout_secs)),
        kill_grace_period: Duration::from_millis(1500),
    };
    proc_req.output_limits = OutputLimits {
        max_stdout_bytes: MAX_OPENOCD_STREAM_BYTES,
        max_stderr_bytes: MAX_OPENOCD_STREAM_BYTES,
    };

    let (chunk_tx, chunk_rx) = mpsc::channel::<ProcessOutputChunk>(256);
    let log_forwarder = tokio::spawn(forward_openocd_logs_and_stages(
        chunk_rx,
        event_tx.clone(),
        log_tx.clone(),
    ));
    let write_result = ProcessRunner::new()
        .run(proc_req, cancel.clone(), Some(chunk_tx))
        .await;
    let mut dropped_log_chunks = log_forwarder.await.unwrap_or(0);
    let mut combined_log = combine_process_output(&write_result);

    let skip_or_not = |enabled: bool| {
        if enabled {
            FlashStepOutcome::NotAttempted
        } else {
            FlashStepOutcome::Skipped
        }
    };

    let mut status = FlashStatus::Succeeded;
    let mut failure_kind: Option<FlashFailureKind> = None;
    let mut failure_message: Option<String> = None;
    let mut program_outcome = FlashStepOutcome::NotAttempted;
    let mut verify_outcome = skip_or_not(request.options.verify);
    let mut reset_outcome = skip_or_not(request.options.reset_and_run);

    let write_ok = match &write_result.status {
        ProcessExitStatus::Cancelled => {
            status = FlashStatus::Cancelled;
            failure_kind = Some(FlashFailureKind::Cancelled);
            failure_message = Some(pinara_core::tr!(
                "engine.flash.backend_cancelled_terminated",
                backend = backend.label()
            ));
            program_outcome = FlashStepOutcome::Failed;
            false
        }
        ProcessExitStatus::TimedOut => {
            status = FlashStatus::TimedOut;
            failure_kind = Some(FlashFailureKind::TimedOut);
            failure_message = Some(pinara_core::tr!(
                "engine.flash.backend_timeout_terminated",
                backend = backend.label(),
                secs = timeout_secs
            ));
            program_outcome = FlashStepOutcome::Failed;
            false
        }
        ProcessExitStatus::SpawnFailed(err) => {
            status = FlashStatus::Failed;
            failure_kind = Some(FlashFailureKind::Unknown);
            failure_message = Some(pinara_core::tr!(
                "engine.flash.backend_exec_spawn_failed",
                backend = backend.label(),
                err = err
            ));
            false
        }
        ProcessExitStatus::Terminated => {
            status = FlashStatus::Failed;
            failure_kind = Some(FlashFailureKind::Unknown);
            failure_message = Some(pinara_core::tr!(
                "engine.flash.backend_terminated",
                backend = backend.label()
            ));
            program_outcome = FlashStepOutcome::Failed;
            false
        }
        ProcessExitStatus::Exited(0) => {
            let parsed = parse_pyocd_output(&combined_log);
            if !parsed.programming_finished || parsed.programming_failed {
                status = FlashStatus::Failed;
                failure_kind = Some(FlashFailureKind::ProgramWriteFailed);
                failure_message =
                    Some(pinara_core::tr!("engine.flash.pyocd_missing_program_confirmed").into());
                program_outcome = FlashStepOutcome::Failed;
                false
            } else {
                program_outcome = FlashStepOutcome::Succeeded;
                true
            }
        }
        ProcessExitStatus::Exited(code) => {
            let kind = classify_pyocd_failure(&combined_log);
            status = FlashStatus::Failed;
            failure_kind = Some(kind);
            failure_message = Some(pinara_core::tr!(
                "engine.flash.backend_exit_code_no_retry",
                backend = backend.label(),
                kind = kind.label(),
                code = code
            ));
            program_outcome = FlashStepOutcome::Failed;
            false
        }
    };

    // Step 3: Byte-exact readback verification via `pyocd cmd ... -c "savemem ..."` when verify is enabled.
    let mut verify_ok = !request.options.verify;
    if write_ok && request.options.verify {
        emit_stage(&event_tx, FlashStage::VerifyingFlash).await;
        let rb_seq = PYOCD_READBACK_SEQ.fetch_add(1, Ordering::Relaxed);
        let rb_dir =
            std::env::temp_dir().join(format!("pinara-pyocd-rb-{}-{rb_seq}", std::process::id()));
        let _cleanup = TempDirCleanup(rb_dir.clone());
        if let Err(err) = tokio::fs::create_dir_all(&rb_dir).await {
            status = FlashStatus::Failed;
            failure_kind = Some(FlashFailureKind::VerifyFailed);
            failure_message = Some(pinara_core::tr!(
                "engine.flash.pyocd_readback_verify_failed",
                detail = err
            ));
            verify_outcome = FlashStepOutcome::Failed;
        } else {
            let mut specs = Vec::with_capacity(expected_segments.len());
            for (idx, seg) in expected_segments.iter().enumerate() {
                specs.push((
                    seg.address,
                    seg.bytes.len(),
                    rb_dir.join(format!("seg_{idx}.bin")),
                ));
            }
            match build_pyocd_readback_plan(&request.chip, &exact_uid, &specs) {
                Ok(rb_args) => {
                    let mut rb_req = ProcessRequest::new(
                        request.task_id,
                        executable.as_os_str().to_os_string(),
                        working_dir.clone(),
                    );
                    rb_req.workspace_id = request.workspace_id;
                    rb_req.workspace_epoch = request.workspace_epoch;
                    rb_req.args = rb_args.iter().map(OsString::from).collect();
                    rb_req.timeout_policy = TimeoutPolicy {
                        wall_timeout: Some(Duration::from_secs(timeout_secs)),
                        kill_grace_period: Duration::from_millis(1500),
                    };
                    rb_req.output_limits = OutputLimits {
                        max_stdout_bytes: MAX_OPENOCD_STREAM_BYTES,
                        max_stderr_bytes: MAX_OPENOCD_STREAM_BYTES,
                    };
                    let (rb_tx, rb_rx) = mpsc::channel::<ProcessOutputChunk>(128);
                    let rb_fwd =
                        tokio::spawn(forward_openocd_logs_and_stages(rb_rx, None, log_tx.clone()));
                    let rb_res = ProcessRunner::new()
                        .run(rb_req, cancel.clone(), Some(rb_tx))
                        .await;
                    dropped_log_chunks += rb_fwd.await.unwrap_or(0);
                    let rb_text = combine_process_output(&rb_res);
                    if !rb_text.trim().is_empty() {
                        combined_log.push('\n');
                        combined_log.push_str(&rb_text);
                    }
                    match rb_res.status {
                        ProcessExitStatus::Cancelled => {
                            status = FlashStatus::Cancelled;
                            failure_kind = Some(FlashFailureKind::Cancelled);
                            failure_message = Some(pinara_core::tr!(
                                "engine.flash.backend_cancelled_terminated",
                                backend = backend.label()
                            ));
                            verify_outcome = FlashStepOutcome::Failed;
                        }
                        ProcessExitStatus::TimedOut => {
                            status = FlashStatus::TimedOut;
                            failure_kind = Some(FlashFailureKind::TimedOut);
                            failure_message = Some(pinara_core::tr!(
                                "engine.flash.backend_timeout_terminated",
                                backend = backend.label(),
                                secs = timeout_secs
                            ));
                            verify_outcome = FlashStepOutcome::Failed;
                        }
                        ProcessExitStatus::Exited(0) => {
                            let mut mismatch_detail: Option<String> = None;
                            for (idx, seg) in expected_segments.iter().enumerate() {
                                let rb_file = &specs[idx].2;
                                match tokio::fs::read(rb_file).await {
                                    Ok(actual) => {
                                        if actual.len() != seg.bytes.len() {
                                            mismatch_detail = Some(format!(
                                                "segment #{idx} @ 0x{:08X}: readback {} B != expected {} B",
                                                seg.address,
                                                actual.len(),
                                                seg.bytes.len()
                                            ));
                                            break;
                                        }
                                        if let Some((off, (&got, &exp))) = actual
                                            .iter()
                                            .zip(seg.bytes.iter())
                                            .enumerate()
                                            .find(|(_, (a, b))| a != b)
                                        {
                                            mismatch_detail = Some(format!(
                                                "segment #{idx} mismatch at 0x{:08X}: read 0x{got:02X} != expected 0x{exp:02X}",
                                                seg.address + off as u64
                                            ));
                                            break;
                                        }
                                    }
                                    Err(err) => {
                                        mismatch_detail = Some(format!(
                                            "segment #{idx} @ 0x{:08X} missing readback file: {err}",
                                            seg.address
                                        ));
                                        break;
                                    }
                                }
                            }
                            if let Some(detail) = mismatch_detail {
                                status = FlashStatus::Failed;
                                failure_kind = Some(FlashFailureKind::VerifyFailed);
                                failure_message = Some(pinara_core::tr!(
                                    "engine.flash.pyocd_readback_verify_failed",
                                    detail = detail
                                ));
                                verify_outcome = FlashStepOutcome::Failed;
                            } else {
                                verify_outcome = FlashStepOutcome::Succeeded;
                                verify_ok = true;
                            }
                        }
                        other => {
                            status = FlashStatus::Failed;
                            failure_kind = Some(FlashFailureKind::VerifyFailed);
                            failure_message = Some(pinara_core::tr!(
                                "engine.flash.pyocd_readback_verify_failed",
                                detail = format!("{other:?}: {}", rb_text.trim())
                            ));
                            verify_outcome = FlashStepOutcome::Failed;
                        }
                    }
                }
                Err(err) => {
                    status = FlashStatus::Failed;
                    failure_kind = Some(FlashFailureKind::VerifyFailed);
                    failure_message = Some(err.to_string());
                    verify_outcome = FlashStepOutcome::Failed;
                }
            }
        }
    }

    // Step 4: Explicit target reset ONLY when `reset_and_run` is enabled and write/verify succeeded.
    if write_ok && verify_ok && request.options.reset_and_run {
        emit_stage(&event_tx, FlashStage::ResettingTarget).await;
        match build_pyocd_reset_plan(&request.chip, &exact_uid) {
            Ok(rst_args) => {
                let mut rst_req = ProcessRequest::new(
                    request.task_id,
                    executable.as_os_str().to_os_string(),
                    working_dir,
                );
                rst_req.workspace_id = request.workspace_id;
                rst_req.workspace_epoch = request.workspace_epoch;
                rst_req.args = rst_args.iter().map(OsString::from).collect();
                rst_req.timeout_policy = TimeoutPolicy {
                    wall_timeout: Some(Duration::from_secs(timeout_secs.min(30))),
                    kill_grace_period: Duration::from_millis(1500),
                };
                rst_req.output_limits = OutputLimits {
                    max_stdout_bytes: 512 * 1024,
                    max_stderr_bytes: 512 * 1024,
                };
                let rst_res = ProcessRunner::new()
                    .run(rst_req, cancel.clone(), None)
                    .await;
                let rst_text = combine_process_output(&rst_res);
                if !rst_text.trim().is_empty() {
                    combined_log.push('\n');
                    combined_log.push_str(&rst_text);
                }
                match rst_res.status {
                    ProcessExitStatus::Cancelled => {
                        status = FlashStatus::Cancelled;
                        failure_kind = Some(FlashFailureKind::Cancelled);
                        failure_message = Some(pinara_core::tr!(
                            "engine.flash.backend_cancelled_terminated",
                            backend = backend.label()
                        ));
                        reset_outcome = FlashStepOutcome::Failed;
                    }
                    ProcessExitStatus::TimedOut => {
                        status = FlashStatus::TimedOut;
                        failure_kind = Some(FlashFailureKind::TimedOut);
                        failure_message = Some(pinara_core::tr!(
                            "engine.flash.backend_timeout_terminated",
                            backend = backend.label(),
                            secs = timeout_secs.min(30)
                        ));
                        reset_outcome = FlashStepOutcome::Failed;
                    }
                    ProcessExitStatus::Exited(0)
                        if !rst_text.to_ascii_lowercase().contains("error")
                            && !rst_text.to_ascii_lowercase().contains("critical") =>
                    {
                        reset_outcome = FlashStepOutcome::Succeeded;
                    }
                    other => {
                        status = FlashStatus::Failed;
                        failure_kind = Some(FlashFailureKind::ResetFailed);
                        failure_message = Some(pinara_core::tr!(
                            "engine.flash.pyocd_reset_failed",
                            detail = format!("{other:?}: {}", rst_text.trim())
                        ));
                        reset_outcome = FlashStepOutcome::Failed;
                    }
                }
            }
            Err(err) => {
                status = FlashStatus::Failed;
                failure_kind = Some(FlashFailureKind::ResetFailed);
                failure_message = Some(err.to_string());
                reset_outcome = FlashStepOutcome::Failed;
            }
        }
    }

    let (backend_log_tail, backend_log_truncated) =
        tail_lines(&combined_log, DEFAULT_FLASH_LOG_TAIL_LINES);
    emit_stage(&event_tx, FlashStage::RecordingResult).await;
    let profile = request
        .chip
        .to_device_profile(exact_selector.probe_kind, backend);
    let record = FlashRecord {
        schema_version: FLASH_RECORD_SCHEMA_VERSION,
        record_id,
        task_id: request.task_id.0,
        workspace_root: strip_windows_verbatim_prefix(&request.workspace_root),
        artifact_id: request.artifact.artifact_id.clone(),
        snapshot_elf_path: strip_windows_verbatim_prefix(&request.artifact.snapshot_elf_path),
        elf_sha256: request.artifact.elf_sha256.clone(),
        elf_byte_len: request.artifact.elf_byte_len,
        profile_id: profile.id,
        profile_display_name: profile.display_name,
        support_tier,
        probe_identity: ProbeIdentity {
            probe_kind: exact_selector.probe_kind,
            requested_serial: Some(exact_uid),
            firmware_version: None,
            vid_pid: None,
        },
        openocd_path: strip_windows_verbatim_prefix(&executable),
        openocd_args: flash_args,
        backend_kind: backend,
        chip_id: Some(request.chip.chip_id.clone()),
        program_image_path: program_image
            .is_separate_from_symbols
            .then(|| strip_windows_verbatim_prefix(program_image.path)),
        program_image_sha256: program_image
            .is_separate_from_symbols
            .then(|| program_image.sha256.to_owned()),
        program_image_byte_len: program_image
            .is_separate_from_symbols
            .then_some(program_image.byte_len),
        program_image_format: program_image
            .is_separate_from_symbols
            .then_some(program_image.format),
        program_image_base_address: program_image
            .is_separate_from_symbols
            .then_some(program_image.base_address)
            .flatten(),
        started_at_ms,
        finished_at_ms: current_unix_ms(),
        duration_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
        status,
        failure_kind,
        failure_message,
        program_outcome,
        verify_outcome,
        reset_outcome,
        observed_voltage_v: None,
        observed_device_id: None,
        observed_flash_size_kib: None,
        backend_log_tail,
        backend_log_truncated,
    };

    let (record_persisted_path, record_persist_warning) =
        persist_flash_record(record_store, &record).await;
    emit_stage(&event_tx, FlashStage::Finished).await;
    let outcome = FlashRunOutcome {
        workspace_id: request.workspace_id,
        workspace_epoch: request.workspace_epoch,
        record,
        parsed_output: ParsedOpenOcdOutput::default(),
        process_result: Some(write_result),
        dropped_log_chunks,
        record_persisted_path,
        record_persist_warning,
    };
    if let Some(tx) = &event_tx {
        let _ = tx
            .send(FlashEvent::Finished(Box::new(outcome.clone())))
            .await;
    }
    outcome
}

#[allow(clippy::too_many_arguments)]
async fn early_backend_failure(
    request: &RoutedFlashRequest,
    backend: DeviceBackendKind,
    support_tier: SupportTier,
    started_at_ms: u64,
    elapsed: Duration,
    status: FlashStatus,
    failure_kind: FlashFailureKind,
    failure_message: String,
    executable: PathBuf,
    args: Vec<String>,
    record_store: Option<&FlashRecordStore>,
    event_tx: &Option<mpsc::Sender<FlashEvent>>,
) -> FlashRunOutcome {
    emit_stage(event_tx, FlashStage::RecordingResult).await;
    let profile = request
        .chip
        .to_device_profile(request.probe_selector.probe_kind, backend);
    let record = FlashRecord {
        schema_version: FLASH_RECORD_SCHEMA_VERSION,
        record_id: next_flash_record_id(started_at_ms, request.task_id),
        task_id: request.task_id.0,
        workspace_root: strip_windows_verbatim_prefix(&request.workspace_root),
        artifact_id: request.artifact.artifact_id.clone(),
        snapshot_elf_path: strip_windows_verbatim_prefix(&request.artifact.snapshot_elf_path),
        elf_sha256: request.artifact.elf_sha256.clone(),
        elf_byte_len: request.artifact.elf_byte_len,
        profile_id: profile.id,
        profile_display_name: profile.display_name,
        support_tier,
        probe_identity: ProbeIdentity {
            probe_kind: request.probe_selector.probe_kind,
            requested_serial: request.probe_selector.normalized_serial(),
            firmware_version: None,
            vid_pid: None,
        },
        openocd_path: strip_windows_verbatim_prefix(&executable),
        openocd_args: args,
        backend_kind: backend,
        chip_id: Some(request.chip.chip_id.clone()),
        program_image_path: None,
        program_image_sha256: None,
        program_image_byte_len: None,
        program_image_format: None,
        program_image_base_address: None,
        started_at_ms,
        finished_at_ms: current_unix_ms(),
        duration_ms: elapsed.as_millis().min(u128::from(u64::MAX)) as u64,
        status,
        failure_kind: Some(failure_kind),
        failure_message: Some(failure_message),
        program_outcome: FlashStepOutcome::NotAttempted,
        verify_outcome: if request.options.verify {
            FlashStepOutcome::NotAttempted
        } else {
            FlashStepOutcome::Skipped
        },
        reset_outcome: if request.options.reset_and_run {
            FlashStepOutcome::NotAttempted
        } else {
            FlashStepOutcome::Skipped
        },
        observed_voltage_v: None,
        observed_device_id: None,
        observed_flash_size_kib: None,
        backend_log_tail: Vec::new(),
        backend_log_truncated: false,
    };

    let (record_persisted_path, record_persist_warning) =
        persist_flash_record(record_store, &record).await;
    emit_stage(event_tx, FlashStage::Finished).await;
    let outcome = FlashRunOutcome {
        workspace_id: request.workspace_id,
        workspace_epoch: request.workspace_epoch,
        record,
        parsed_output: ParsedOpenOcdOutput::default(),
        process_result: None,
        dropped_log_chunks: 0,
        record_persisted_path,
        record_persist_warning,
    };
    if let Some(tx) = event_tx {
        let _ = tx
            .send(FlashEvent::Finished(Box::new(outcome.clone())))
            .await;
    }
    outcome
}

/// Request for an isolated ST-LINK maintenance operation via `STM32_Programmer_CLI.exe` (F2-03).
#[derive(Debug, Clone)]
pub struct StLinkMaintenanceRequest {
    pub task_id: TaskId,
    pub workspace_id: WorkspaceId,
    pub workspace_epoch: WorkspaceEpoch,
    pub working_dir: PathBuf,
    pub cube_programmer_executable: PathBuf,
    pub chip: TargetChipSpec,
    pub probe_selector: ProbeSelector,
    pub action: StLinkMaintenanceAction,
    pub confirmation: Option<StLinkMaintenanceConfirmation>,
    pub timeout_secs: u64,
}

/// Result of an explicit ST-LINK maintenance invocation.
#[derive(Debug, Clone)]
pub struct StLinkMaintenanceOutcome {
    pub task_id: TaskId,
    pub workspace_id: WorkspaceId,
    pub workspace_epoch: WorkspaceEpoch,
    pub action: StLinkMaintenanceAction,
    pub succeeded: bool,
    pub summary_message: String,
    pub parsed_output: ParsedCubeProgrammerOutput,
    pub raw_output: String,
    pub duration_ms: u64,
}

/// Request to open an interactive ST-LINK maintenance session holding a continuous `DeviceLease`
/// across target inspection, user confirmation, pre-execution re-verification, and execution (P1-3).
#[derive(Debug, Clone)]
pub struct StLinkMaintenanceInspectRequest {
    pub task_id: TaskId,
    pub workspace_id: WorkspaceId,
    pub workspace_epoch: WorkspaceEpoch,
    pub working_dir: PathBuf,
    pub cube_programmer_executable: PathBuf,
    pub chip: TargetChipSpec,
    pub probe_selector: ProbeSelector,
    pub timeout_secs: u64,
}

/// Interactive ST-LINK maintenance session keeping one continuous `DeviceLease` alive between
/// read-only target inspection and confirmed destructive execution (P1-3).
pub struct StLinkMaintenanceSession {
    _lease: DeviceLease,
    workspace_id: WorkspaceId,
    workspace_epoch: WorkspaceEpoch,
    working_dir: PathBuf,
    cube_programmer_executable: PathBuf,
    chip: TargetChipSpec,
    probe_selector: ProbeSelector,
    observed_target: ObservedStLinkTarget,
    inspect_outcome: StLinkMaintenanceOutcome,
    timeout_secs: u64,
}

impl StLinkMaintenanceSession {
    #[allow(clippy::result_large_err)]
    pub async fn open_and_inspect(
        request: StLinkMaintenanceInspectRequest,
        device_locks: &DeviceLockRegistry,
        cancel: CancelToken,
    ) -> Result<Self, StLinkMaintenanceOutcome> {
        let started = Instant::now();
        if cancel.is_cancelled() {
            return Err(StLinkMaintenanceOutcome {
                task_id: request.task_id,
                workspace_id: request.workspace_id,
                workspace_epoch: request.workspace_epoch,
                action: StLinkMaintenanceAction::ReadDeviceInfo,
                succeeded: false,
                summary_message: pinara_core::tr!("engine.flash.maint_cancelled").to_string(),
                parsed_output: ParsedCubeProgrammerOutput::default(),
                raw_output: String::new(),
                duration_ms: started.elapsed().as_millis() as u64,
            });
        }

        if let Err(err) = DeviceBackendRouter::route(
            &request.chip,
            &request.probe_selector,
            DeviceOperationKind::Maintenance,
            DeviceBackendPreference::CubeProgrammerCli,
        ) {
            return Err(StLinkMaintenanceOutcome {
                task_id: request.task_id,
                workspace_id: request.workspace_id,
                workspace_epoch: request.workspace_epoch,
                action: StLinkMaintenanceAction::ReadDeviceInfo,
                succeeded: false,
                summary_message: err.to_string(),
                parsed_output: ParsedCubeProgrammerOutput::default(),
                raw_output: String::new(),
                duration_ms: started.elapsed().as_millis() as u64,
            });
        }

        let read_args = match build_cube_programmer_maintenance_plan(
            &request.chip,
            &request.probe_selector,
            StLinkMaintenanceAction::ReadDeviceInfo,
            None,
        ) {
            Ok(args) => args,
            Err(err) => {
                return Err(StLinkMaintenanceOutcome {
                    task_id: request.task_id,
                    workspace_id: request.workspace_id,
                    workspace_epoch: request.workspace_epoch,
                    action: StLinkMaintenanceAction::ReadDeviceInfo,
                    succeeded: false,
                    summary_message: err.to_string(),
                    parsed_output: ParsedCubeProgrammerOutput::default(),
                    raw_output: String::new(),
                    duration_ms: started.elapsed().as_millis() as u64,
                });
            }
        };

        let lease = match device_locks.try_acquire(
            &request.probe_selector,
            request.task_id,
            request.workspace_id,
            DeviceOperationKind::Maintenance,
            pinara_core::tr!(
                "engine.flash.op_maint_label",
                action = StLinkMaintenanceAction::ReadDeviceInfo.label()
            ),
        ) {
            Ok(lease) => lease,
            Err(err) => {
                return Err(StLinkMaintenanceOutcome {
                    task_id: request.task_id,
                    workspace_id: request.workspace_id,
                    workspace_epoch: request.workspace_epoch,
                    action: StLinkMaintenanceAction::ReadDeviceInfo,
                    succeeded: false,
                    summary_message: err.to_string(),
                    parsed_output: ParsedCubeProgrammerOutput::default(),
                    raw_output: String::new(),
                    duration_ms: started.elapsed().as_millis() as u64,
                });
            }
        };

        let (inspect_outcome, observed) = execute_cube_read_target_under_lease(
            request.task_id,
            request.workspace_id,
            request.workspace_epoch,
            &request.working_dir,
            &request.cube_programmer_executable,
            Some(&request.chip),
            &request.probe_selector,
            &read_args,
            request.timeout_secs,
            started,
            cancel,
        )
        .await;

        let Some(observed_target) = observed else {
            drop(lease);
            return Err(inspect_outcome);
        };

        Ok(Self {
            _lease: lease,
            workspace_id: request.workspace_id,
            workspace_epoch: request.workspace_epoch,
            working_dir: request.working_dir,
            cube_programmer_executable: request.cube_programmer_executable,
            chip: request.chip,
            probe_selector: request.probe_selector,
            observed_target,
            inspect_outcome,
            timeout_secs: request.timeout_secs,
        })
    }

    pub fn observed_target(&self) -> &ObservedStLinkTarget {
        &self.observed_target
    }

    pub fn inspect_outcome(&self) -> &StLinkMaintenanceOutcome {
        &self.inspect_outcome
    }

    pub fn probe_selector(&self) -> &ProbeSelector {
        &self.probe_selector
    }

    pub fn build_confirmation(
        &self,
        action: StLinkMaintenanceAction,
    ) -> Option<StLinkMaintenanceConfirmation> {
        StLinkMaintenanceConfirmation::from_observed(action, &self.chip, &self.observed_target)
    }

    /// Executes a confirmed destructive action under the SAME held `DeviceLease`, performing a
    /// live pre-execution target & probe serial re-verification immediately before dispatching `-e all` or `-rdu`.
    pub async fn execute_confirmed(
        self,
        task_id: TaskId,
        action: StLinkMaintenanceAction,
        confirmation: StLinkMaintenanceConfirmation,
        cancel: CancelToken,
    ) -> StLinkMaintenanceOutcome {
        let started = Instant::now();
        if cancel.is_cancelled() {
            return StLinkMaintenanceOutcome {
                task_id,
                workspace_id: self.workspace_id,
                workspace_epoch: self.workspace_epoch,
                action,
                succeeded: false,
                summary_message: pinara_core::tr!("engine.flash.maint_cancelled").to_string(),
                parsed_output: ParsedCubeProgrammerOutput::default(),
                raw_output: String::new(),
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }

        let mut resolved_chip = self.chip.clone();
        if let Some(loader) = &resolved_chip.external_loader
            && !loader.is_file()
            && let Some(file_name) = loader.file_name()
            && let Some(bin_dir) = self.cube_programmer_executable.parent()
        {
            let st_candidate = bin_dir.join("ExternalLoader").join(file_name);
            if st_candidate.is_file() {
                resolved_chip.external_loader = Some(st_candidate);
            }
        }

        // Validate against original `self.chip` scope first, then construct concrete CLI args with resolved loader path.
        if let Err(err) = build_cube_programmer_maintenance_plan(
            &self.chip,
            &self.probe_selector,
            action,
            Some(&confirmation),
        ) {
            return StLinkMaintenanceOutcome {
                task_id,
                workspace_id: self.workspace_id,
                workspace_epoch: self.workspace_epoch,
                action,
                succeeded: false,
                summary_message: err.to_string(),
                parsed_output: ParsedCubeProgrammerOutput::default(),
                raw_output: String::new(),
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }

        let confirmed_for_resolved = StLinkMaintenanceConfirmation::from_observed(
            action,
            &resolved_chip,
            &self.observed_target,
        );
        let destructive_args = match build_cube_programmer_maintenance_plan(
            &resolved_chip,
            &self.probe_selector,
            action,
            confirmed_for_resolved.as_ref().or(Some(&confirmation)),
        ) {
            Ok(args) => args,
            Err(err) => {
                return StLinkMaintenanceOutcome {
                    task_id,
                    workspace_id: self.workspace_id,
                    workspace_epoch: self.workspace_epoch,
                    action,
                    succeeded: false,
                    summary_message: err.to_string(),
                    parsed_output: ParsedCubeProgrammerOutput::default(),
                    raw_output: String::new(),
                    duration_ms: started.elapsed().as_millis() as u64,
                };
            }
        };

        execute_destructive_cube_with_precheck_under_lease(
            task_id,
            self.workspace_id,
            self.workspace_epoch,
            &self.working_dir,
            &self.cube_programmer_executable,
            &self.chip,
            &self.probe_selector,
            action,
            &confirmation,
            &destructive_args,
            self.timeout_secs,
            started,
            cancel,
        )
        .await
    }
}

/// A connection check can discover the board before a project part has been chosen.
pub struct CubeProbeRequest {
    pub task_id: TaskId,
    pub workspace_id: WorkspaceId,
    pub workspace_epoch: WorkspaceEpoch,
    pub working_dir: PathBuf,
    pub executable: PathBuf,
    pub probe: ProbeSelector,
    pub speed_khz: Option<u32>,
}

pub async fn run_cube_probe_check(
    request: CubeProbeRequest,
    locks: &DeviceLockRegistry,
    cancel: CancelToken,
) -> Result<ObservedStLinkTarget, String> {
    let args = pinara_core::flash::build_cube_probe_plan(&request.probe, request.speed_khz)
        .map_err(|err| err.to_string())?;
    let _lease = locks
        .try_acquire(
            &request.probe,
            request.task_id,
            request.workspace_id,
            DeviceOperationKind::ProbeCheck,
            pinara_core::tr!("devices.flash.action_probe_check").to_owned(),
        )
        .map_err(|err| err.to_string())?;
    let (outcome, observed) = execute_cube_read_target_under_lease(
        request.task_id,
        request.workspace_id,
        request.workspace_epoch,
        &request.working_dir,
        &request.executable,
        None,
        &request.probe,
        &args,
        pinara_core::DEFAULT_PROBE_CHECK_TIMEOUT_SECS,
        Instant::now(),
        cancel,
    )
    .await;
    observed.ok_or(outcome.summary_message)
}

#[allow(clippy::too_many_arguments)]
async fn execute_cube_read_target_under_lease(
    task_id: TaskId,
    workspace_id: WorkspaceId,
    workspace_epoch: WorkspaceEpoch,
    working_dir: &Path,
    cube_exe: &Path,
    chip: Option<&TargetChipSpec>,
    probe_selector: &ProbeSelector,
    read_args: &[String],
    timeout_secs: u64,
    started: Instant,
    cancel: CancelToken,
) -> (StLinkMaintenanceOutcome, Option<ObservedStLinkTarget>) {
    let wd = if working_dir.is_dir() {
        strip_windows_verbatim_prefix(working_dir)
    } else {
        std::env::temp_dir()
    };
    let eff_timeout = if timeout_secs == 0 { 60 } else { timeout_secs };
    let mut proc_req = ProcessRequest::new(task_id, cube_exe.as_os_str().to_os_string(), wd);
    proc_req.workspace_id = workspace_id;
    proc_req.workspace_epoch = workspace_epoch;
    proc_req.args = read_args.iter().map(OsString::from).collect();
    proc_req.timeout_policy = TimeoutPolicy {
        wall_timeout: Some(Duration::from_secs(eff_timeout)),
        kill_grace_period: Duration::from_millis(1500),
    };
    proc_req.output_limits = OutputLimits {
        max_stdout_bytes: 1024 * 1024,
        max_stderr_bytes: 1024 * 1024,
    };

    let proc_result = ProcessRunner::new().run(proc_req, cancel, None).await;
    let raw_output = combine_process_output(&proc_result);
    let parsed = parse_cube_programmer_output(&raw_output);
    let duration_ms = started.elapsed().as_millis() as u64;
    let action = StLinkMaintenanceAction::ReadDeviceInfo;

    match &proc_result.status {
        ProcessExitStatus::Exited(0) => {
            // P2-7 + P1-3: ReadDeviceInfo requires BOTH parsed target `Device ID` evidence AND
            // observed `ST-LINK SN` evidence (never succeeds on bare probe serial alone).
            let Some(observed) = ObservedStLinkTarget::from_parsed_cube(&parsed, None) else {
                let msg = pinara_core::tr!(
                    "engine.flash.maint_failed",
                    action = action.label(),
                    detail = pinara_core::tr!("engine.flash.cube_maint_missing_target_evidence")
                );
                return (
                    StLinkMaintenanceOutcome {
                        task_id,
                        workspace_id,
                        workspace_epoch,
                        action,
                        succeeded: false,
                        summary_message: msg,
                        parsed_output: parsed,
                        raw_output,
                        duration_ms,
                    },
                    None,
                );
            };

            let check = match chip {
                Some(chip) => {
                    validate_observed_stlink_target_for_chip(chip, probe_selector, &observed)
                }
                None => {
                    pinara_core::flash::validate_observed_stlink_probe(probe_selector, &observed)
                }
            };
            if let Err(mismatch) = check {
                return (
                    StLinkMaintenanceOutcome {
                        task_id,
                        workspace_id,
                        workspace_epoch,
                        action,
                        succeeded: false,
                        summary_message: mismatch.to_string(),
                        parsed_output: parsed,
                        raw_output,
                        duration_ms,
                    },
                    None,
                );
            }

            let ok_outcome = StLinkMaintenanceOutcome {
                task_id,
                workspace_id,
                workspace_epoch,
                action,
                succeeded: true,
                summary_message: pinara_core::tr!(
                    "engine.flash.maint_succeeded",
                    action = action.label(),
                    ms = duration_ms
                ),
                parsed_output: parsed,
                raw_output,
                duration_ms,
            };
            (ok_outcome, Some(observed))
        }
        ProcessExitStatus::Cancelled => (
            StLinkMaintenanceOutcome {
                task_id,
                workspace_id,
                workspace_epoch,
                action,
                succeeded: false,
                summary_message: pinara_core::tr!("engine.flash.maint_cancelled").to_string(),
                parsed_output: parsed,
                raw_output,
                duration_ms,
            },
            None,
        ),
        ProcessExitStatus::TimedOut => (
            StLinkMaintenanceOutcome {
                task_id,
                workspace_id,
                workspace_epoch,
                action,
                succeeded: false,
                summary_message: pinara_core::tr!(
                    "engine.flash.backend_timeout_terminated",
                    backend = DeviceBackendKind::CubeProgrammerCli.label(),
                    secs = eff_timeout
                ),
                parsed_output: parsed,
                raw_output,
                duration_ms,
            },
            None,
        ),
        ProcessExitStatus::SpawnFailed(err) => (
            StLinkMaintenanceOutcome {
                task_id,
                workspace_id,
                workspace_epoch,
                action,
                succeeded: false,
                summary_message: pinara_core::tr!(
                    "engine.flash.backend_exec_spawn_failed",
                    backend = DeviceBackendKind::CubeProgrammerCli.label(),
                    err = err
                ),
                parsed_output: parsed,
                raw_output,
                duration_ms,
            },
            None,
        ),
        ProcessExitStatus::Terminated => (
            StLinkMaintenanceOutcome {
                task_id,
                workspace_id,
                workspace_epoch,
                action,
                succeeded: false,
                summary_message: pinara_core::tr!(
                    "engine.flash.backend_terminated",
                    backend = DeviceBackendKind::CubeProgrammerCli.label()
                ),
                parsed_output: parsed,
                raw_output,
                duration_ms,
            },
            None,
        ),
        ProcessExitStatus::Exited(code) => {
            let kind = classify_cube_programmer_failure(&raw_output);
            (
                StLinkMaintenanceOutcome {
                    task_id,
                    workspace_id,
                    workspace_epoch,
                    action,
                    succeeded: false,
                    summary_message: pinara_core::tr!(
                        "engine.flash.maint_failed",
                        action = action.label(),
                        detail = format!("{} (exit {code})", kind.label())
                    ),
                    parsed_output: parsed,
                    raw_output,
                    duration_ms,
                },
                None,
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_destructive_cube_with_precheck_under_lease(
    task_id: TaskId,
    workspace_id: WorkspaceId,
    workspace_epoch: WorkspaceEpoch,
    working_dir: &Path,
    cube_exe: &Path,
    chip: &TargetChipSpec,
    probe_selector: &ProbeSelector,
    action: StLinkMaintenanceAction,
    confirmation: &StLinkMaintenanceConfirmation,
    destructive_args: &[String],
    timeout_secs: u64,
    started: Instant,
    cancel: CancelToken,
) -> StLinkMaintenanceOutcome {
    // Live pre-execution re-verification immediately before dispatching `-e all` or `-rdu`!
    let precheck_args = match build_cube_programmer_maintenance_plan(
        chip,
        probe_selector,
        StLinkMaintenanceAction::ReadDeviceInfo,
        None,
    ) {
        Ok(args) => args,
        Err(err) => {
            return StLinkMaintenanceOutcome {
                task_id,
                workspace_id,
                workspace_epoch,
                action,
                succeeded: false,
                summary_message: err.to_string(),
                parsed_output: ParsedCubeProgrammerOutput::default(),
                raw_output: String::new(),
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }
    };

    let (precheck_outcome, observed_opt) = execute_cube_read_target_under_lease(
        task_id,
        workspace_id,
        workspace_epoch,
        working_dir,
        cube_exe,
        Some(chip),
        probe_selector,
        &precheck_args,
        timeout_secs,
        started,
        cancel.clone(),
    )
    .await;

    let Some(live_target) = observed_opt else {
        return StLinkMaintenanceOutcome {
            action,
            succeeded: false,
            ..precheck_outcome
        };
    };

    if !live_target
        .probe_serial
        .trim()
        .eq_ignore_ascii_case(confirmation.probe_serial.trim())
    {
        return StLinkMaintenanceOutcome {
            task_id,
            workspace_id,
            workspace_epoch,
            action,
            succeeded: false,
            summary_message: pinara_core::tr!(
                "core.flash.err_maintenance_probe_changed",
                expected = confirmation.probe_serial,
                observed = live_target.probe_serial
            ),
            parsed_output: precheck_outcome.parsed_output,
            raw_output: precheck_outcome.raw_output,
            duration_ms: started.elapsed().as_millis() as u64,
        };
    }

    if !stm32_device_ids_match(&confirmation.observed_device_id, &live_target.device_id) {
        return StLinkMaintenanceOutcome {
            task_id,
            workspace_id,
            workspace_epoch,
            action,
            succeeded: false,
            summary_message: pinara_core::tr!(
                "core.flash.err_maintenance_target_mismatch",
                observed = live_target.device_id,
                expected = confirmation.observed_device_id
            ),
            parsed_output: precheck_outcome.parsed_output,
            raw_output: precheck_outcome.raw_output,
            duration_ms: started.elapsed().as_millis() as u64,
        };
    }

    if let (Some(conf_kib), Some(live_kib)) = (
        confirmation.observed_flash_size_kib,
        live_target.flash_size_kib,
    ) && conf_kib != live_kib
    {
        return StLinkMaintenanceOutcome {
            task_id,
            workspace_id,
            workspace_epoch,
            action,
            succeeded: false,
            summary_message: pinara_core::tr!("core.flash.err_maintenance_scope_mismatch")
                .to_string(),
            parsed_output: precheck_outcome.parsed_output,
            raw_output: precheck_outcome.raw_output,
            duration_ms: started.elapsed().as_millis() as u64,
        };
    }

    if cancel.is_cancelled() {
        return StLinkMaintenanceOutcome {
            task_id,
            workspace_id,
            workspace_epoch,
            action,
            succeeded: false,
            summary_message: pinara_core::tr!("engine.flash.maint_cancelled").to_string(),
            parsed_output: precheck_outcome.parsed_output,
            raw_output: precheck_outcome.raw_output,
            duration_ms: started.elapsed().as_millis() as u64,
        };
    }

    let wd = if working_dir.is_dir() {
        strip_windows_verbatim_prefix(working_dir)
    } else {
        std::env::temp_dir()
    };
    let eff_timeout = if timeout_secs == 0 { 60 } else { timeout_secs };
    let mut proc_req = ProcessRequest::new(task_id, cube_exe.as_os_str().to_os_string(), wd);
    proc_req.workspace_id = workspace_id;
    proc_req.workspace_epoch = workspace_epoch;
    proc_req.args = destructive_args.iter().map(OsString::from).collect();
    proc_req.timeout_policy = TimeoutPolicy {
        wall_timeout: Some(Duration::from_secs(eff_timeout)),
        kill_grace_period: Duration::from_millis(1500),
    };
    proc_req.output_limits = OutputLimits {
        max_stdout_bytes: 1024 * 1024,
        max_stderr_bytes: 1024 * 1024,
    };

    let proc_result = ProcessRunner::new().run(proc_req, cancel, None).await;
    let raw_output = combine_process_output(&proc_result);
    let parsed = parse_cube_programmer_output(&raw_output);
    let duration_ms = started.elapsed().as_millis() as u64;

    let (succeeded, summary_message) = match &proc_result.status {
        ProcessExitStatus::Exited(0) => {
            let confirmed = match action {
                StLinkMaintenanceAction::ReadDeviceInfo => unreachable!(),
                StLinkMaintenanceAction::MassErase => {
                    parsed.device_id.is_some() && parsed.mass_erase_complete
                }
                StLinkMaintenanceAction::UnlockReadProtectionLevel0 => {
                    parsed.device_id.is_some() && parsed.rdp_unprotected_ok
                }
            };
            if confirmed {
                (
                    true,
                    pinara_core::tr!(
                        "engine.flash.maint_succeeded",
                        action = action.label(),
                        ms = duration_ms
                    ),
                )
            } else {
                let kind = classify_cube_programmer_failure(&raw_output);
                (
                    false,
                    pinara_core::tr!(
                        "engine.flash.maint_failed",
                        action = action.label(),
                        detail = kind.label()
                    ),
                )
            }
        }
        ProcessExitStatus::Cancelled => (
            false,
            pinara_core::tr!("engine.flash.maint_cancelled").to_string(),
        ),
        ProcessExitStatus::TimedOut => (
            false,
            pinara_core::tr!(
                "engine.flash.backend_timeout_terminated",
                backend = DeviceBackendKind::CubeProgrammerCli.label(),
                secs = eff_timeout
            ),
        ),
        ProcessExitStatus::SpawnFailed(err) => (
            false,
            pinara_core::tr!(
                "engine.flash.backend_exec_spawn_failed",
                backend = DeviceBackendKind::CubeProgrammerCli.label(),
                err = err
            ),
        ),
        ProcessExitStatus::Terminated => (
            false,
            pinara_core::tr!(
                "engine.flash.backend_terminated",
                backend = DeviceBackendKind::CubeProgrammerCli.label()
            ),
        ),
        ProcessExitStatus::Exited(code) => {
            let kind = classify_cube_programmer_failure(&raw_output);
            (
                false,
                pinara_core::tr!(
                    "engine.flash.maint_failed",
                    action = action.label(),
                    detail = format!("{} (exit {code})", kind.label())
                ),
            )
        }
    };

    StLinkMaintenanceOutcome {
        task_id,
        workspace_id,
        workspace_epoch,
        action,
        succeeded,
        summary_message,
        parsed_output: parsed,
        raw_output,
        duration_ms,
    }
}

/// Runs an official `STM32_Programmer_CLI` maintenance action (Read Device Info, Mass Erase, or RDP Level 0 regression).
///
/// Enforces unique ST-LINK serial identity (`sn=`), target-bound two-step confirmation + pre-execution
/// target re-verification for destructive operations, exclusive `DeviceLockRegistry` mutual exclusion,
/// and Windows Job Object process-tree cleanup.
pub async fn run_stlink_maintenance(
    request: StLinkMaintenanceRequest,
    device_locks: &DeviceLockRegistry,
    cancel: CancelToken,
) -> StLinkMaintenanceOutcome {
    let started = Instant::now();

    if cancel.is_cancelled() {
        return StLinkMaintenanceOutcome {
            task_id: request.task_id,
            workspace_id: request.workspace_id,
            workspace_epoch: request.workspace_epoch,
            action: request.action,
            succeeded: false,
            summary_message: pinara_core::tr!("engine.flash.maint_cancelled").to_string(),
            parsed_output: ParsedCubeProgrammerOutput::default(),
            raw_output: String::new(),
            duration_ms: started.elapsed().as_millis() as u64,
        };
    }

    if let Err(err) = DeviceBackendRouter::route(
        &request.chip,
        &request.probe_selector,
        DeviceOperationKind::Maintenance,
        DeviceBackendPreference::CubeProgrammerCli,
    ) {
        return StLinkMaintenanceOutcome {
            task_id: request.task_id,
            workspace_id: request.workspace_id,
            workspace_epoch: request.workspace_epoch,
            action: request.action,
            succeeded: false,
            summary_message: err.to_string(),
            parsed_output: ParsedCubeProgrammerOutput::default(),
            raw_output: String::new(),
            duration_ms: started.elapsed().as_millis() as u64,
        };
    }

    let args = match build_cube_programmer_maintenance_plan(
        &request.chip,
        &request.probe_selector,
        request.action,
        request.confirmation.as_ref(),
    ) {
        Ok(args) => args,
        Err(err) => {
            return StLinkMaintenanceOutcome {
                task_id: request.task_id,
                workspace_id: request.workspace_id,
                workspace_epoch: request.workspace_epoch,
                action: request.action,
                succeeded: false,
                summary_message: err.to_string(),
                parsed_output: ParsedCubeProgrammerOutput::default(),
                raw_output: String::new(),
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }
    };

    let _lease = match device_locks.try_acquire(
        &request.probe_selector,
        request.task_id,
        request.workspace_id,
        DeviceOperationKind::Maintenance,
        pinara_core::tr!(
            "engine.flash.op_maint_label",
            action = request.action.label()
        ),
    ) {
        Ok(lease) => lease,
        Err(err) => {
            return StLinkMaintenanceOutcome {
                task_id: request.task_id,
                workspace_id: request.workspace_id,
                workspace_epoch: request.workspace_epoch,
                action: request.action,
                succeeded: false,
                summary_message: err.to_string(),
                parsed_output: ParsedCubeProgrammerOutput::default(),
                raw_output: String::new(),
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }
    };

    match request.action {
        StLinkMaintenanceAction::ReadDeviceInfo => {
            let (outcome, _) = execute_cube_read_target_under_lease(
                request.task_id,
                request.workspace_id,
                request.workspace_epoch,
                &request.working_dir,
                &request.cube_programmer_executable,
                Some(&request.chip),
                &request.probe_selector,
                &args,
                request.timeout_secs,
                started,
                cancel,
            )
            .await;
            outcome
        }
        StLinkMaintenanceAction::MassErase
        | StLinkMaintenanceAction::UnlockReadProtectionLevel0 => {
            let conf = request
                .confirmation
                .as_ref()
                .expect("validated by build_cube_programmer_maintenance_plan");
            execute_destructive_cube_with_precheck_under_lease(
                request.task_id,
                request.workspace_id,
                request.workspace_epoch,
                &request.working_dir,
                &request.cube_programmer_executable,
                &request.chip,
                &request.probe_selector,
                request.action,
                conf,
                &args,
                request.timeout_secs,
                started,
                cancel,
            )
            .await
        }
    }
}
