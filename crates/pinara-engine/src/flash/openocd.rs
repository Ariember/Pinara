use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use pinara_core::{
    BuildArtifact, DEFAULT_FLASH_LOG_TAIL_LINES, DEFAULT_PROBE_CHECK_TIMEOUT_SECS,
    DeviceBackendKind, DeviceOperationKind, DeviceProfile, FLASH_RECORD_SCHEMA_VERSION,
    FlashFailureKind, FlashOptions, FlashRecord, FlashStage, FlashStatus, FlashStepOutcome,
    OutputLimits, OutputStream, ParsedOpenOcdOutput, PinaraError, ProbeIdentity, ProbeSelector,
    ProcessExitStatus, ProcessOutputChunk, ProcessRequest, ProcessResult, TargetChipSpec, TaskId,
    TimeoutPolicy, WorkspaceEpoch, WorkspaceId, build_openocd_flash_plan_with_image,
    build_openocd_probe_plan, classify_flash_failure, parse_elf_header_bytes, parse_openocd_output,
    sha256_hex, strip_windows_verbatim_prefix, validate_artifact_for_write_backend,
    validate_flash_image_bytes,
};
use tokio::sync::mpsc;

use crate::flash::DeviceLockRegistry;
use crate::persistence::{ArtifactPin, ArtifactStore, FlashRecordStore, current_unix_ms};
use crate::process::{CancelToken, ProcessRunner};

/// Default batch flush cadence (~20 Hz) for streaming OpenOCD logs to the UI.
pub const DEFAULT_FLASH_LOG_BATCH_INTERVAL: Duration = Duration::from_millis(50);
/// Flush early if this many chunks accumulate within a single batch window.
pub const DEFAULT_FLASH_LOG_BATCH_MAX_CHUNKS: usize = 32;
/// Bounded OpenOCD process stdout/stderr capture limit (4 MiB per stream).
pub(super) const MAX_OPENOCD_STREAM_BYTES: usize = 4 * 1024 * 1024;

static FLASH_RECORD_SEQ: AtomicU64 = AtomicU64::new(1);

/// A single streamed OpenOCD log chunk tagged with lifecycle stage and timestamp.
#[derive(Debug, Clone)]
pub struct FlashLogChunk {
    pub stage: FlashStage,
    pub stream: OutputStream,
    pub text_lossy: String,
    pub timestamp_ms: u64,
}

/// Batched log payload emitted over a bounded channel separate from critical lifecycle events.
#[derive(Debug, Clone)]
pub struct FlashLogBatch {
    pub chunks: Vec<FlashLogChunk>,
    pub dropped_chunks: u64,
}

/// Critical flash lifecycle events that must never be dropped by log backpressure.
#[derive(Debug, Clone)]
pub enum FlashEvent {
    StageChanged(FlashStage),
    Finished(Box<FlashRunOutcome>),
}

/// Request describing a complete OpenOCD flash + verify + reset execution.
#[derive(Debug, Clone)]
pub struct FlashRequest {
    pub task_id: TaskId,
    pub workspace_id: WorkspaceId,
    pub workspace_epoch: WorkspaceEpoch,
    pub workspace_root: PathBuf,
    pub artifact: BuildArtifact,
    pub openocd_executable: PathBuf,
    pub extra_search_dirs: Vec<PathBuf>,
    pub profile: DeviceProfile,
    pub probe_selector: ProbeSelector,
    pub options: FlashOptions,
}

/// Full structured outcome of `run_openocd_flash_pipeline`.
#[derive(Debug, Clone)]
pub struct FlashRunOutcome {
    pub workspace_id: WorkspaceId,
    pub workspace_epoch: WorkspaceEpoch,
    pub record: FlashRecord,
    pub parsed_output: ParsedOpenOcdOutput,
    pub process_result: Option<ProcessResult>,
    pub dropped_log_chunks: u64,
    pub record_persisted_path: Option<PathBuf>,
    pub record_persist_warning: Option<String>,
}

/// Request for a non-destructive read-only OpenOCD SWD target & Flash probe.
#[derive(Debug, Clone)]
pub struct ProbeCheckRequest {
    pub task_id: TaskId,
    pub workspace_id: WorkspaceId,
    pub workspace_epoch: WorkspaceEpoch,
    pub working_dir: PathBuf,
    pub openocd_executable: PathBuf,
    pub extra_search_dirs: Vec<PathBuf>,
    pub profile: DeviceProfile,
    pub probe_selector: ProbeSelector,
    pub timeout_secs: u64,
}

/// Result of a non-destructive read-only OpenOCD target probe.
#[derive(Debug, Clone)]
pub struct ProbeCheckOutcome {
    pub task_id: TaskId,
    pub workspace_id: WorkspaceId,
    pub workspace_epoch: WorkspaceEpoch,
    pub connected: bool,
    pub failure_kind: Option<FlashFailureKind>,
    pub failure_message: Option<String>,
    pub parsed_output: ParsedOpenOcdOutput,
    pub process_result: Option<ProcessResult>,
    pub duration_ms: u64,
}

/// Executes the Development Plan §9.1 8-step OpenOCD flash pipeline:
/// 1. Pin snapshot in `ArtifactStore` (if supplied) and re-verify ELF existence, SHA-256, and ARM header;
/// 2. Acquire exclusive probe lock in `DeviceLockRegistry` (mutually exclusive with debug & other flashes);
/// 3. Validate profile & build Tcl-escaped OpenOCD command plan;
/// 4. Stream OpenOCD execution via `ProcessRunner` (cancel, timeout, Windows Job Object cleanup);
/// 5. Parse backend output and require explicit backend markers for `Succeeded` / `Verified OK`;
/// 6. Persist `FlashRecord` atomically (if `record_store` supplied) and release device lock + artifact pin.
pub async fn run_openocd_flash_pipeline(
    request: FlashRequest,
    device_locks: &DeviceLockRegistry,
    artifact_store: Option<&ArtifactStore>,
    record_store: Option<&FlashRecordStore>,
    cancel: CancelToken,
    event_tx: Option<mpsc::Sender<FlashEvent>>,
    log_tx: Option<mpsc::Sender<FlashLogBatch>>,
) -> FlashRunOutcome {
    run_openocd_flash_pipeline_with_binding(
        request,
        None,
        None,
        device_locks,
        artifact_store,
        record_store,
        cancel,
        event_tx,
        log_tx,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_openocd_flash_pipeline_with_binding(
    request: FlashRequest,
    resolved_chip: Option<TargetChipSpec>,
    bound_scripts_dir: Option<PathBuf>,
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

    // Pin snapshot ELF and any separate program image so retention cannot prune either while alive.
    let _artifact_pin: Option<ArtifactPin> =
        artifact_store.map(|store| store.pin_artifact(&request.artifact));

    // Step 1: Verify artifact integrity & build consistency
    emit_stage(&event_tx, FlashStage::VerifyingArtifact).await;

    if cancel.is_cancelled() {
        return finalize_early_failure(
            &request,
            record_id,
            started_at_ms,
            started.elapsed(),
            FlashStatus::Cancelled,
            FlashFailureKind::Cancelled,
            pinara_core::tr!("engine.flash.cancelled_before_start").to_string(),
            Vec::new(),
            record_store,
            &event_tx,
        )
        .await;
    }

    if request.artifact.source_state.modified_during_build
        && !request.options.allow_modified_during_build
    {
        return finalize_early_failure(
            &request,
            record_id,
            started_at_ms,
            started.elapsed(),
            FlashStatus::Failed,
            FlashFailureKind::ArtifactIntegrityMismatch,
            pinara_core::tr!("engine.flash.artifact_modified_during_build").to_string(),
            Vec::new(),
            record_store,
            &event_tx,
        )
        .await;
    }

    if let Err(msg) = verify_artifact_snapshot(&request.artifact).await {
        return finalize_early_failure(
            &request,
            record_id,
            started_at_ms,
            started.elapsed(),
            FlashStatus::Failed,
            FlashFailureKind::ArtifactIntegrityMismatch,
            msg,
            Vec::new(),
            record_store,
            &event_tx,
        )
        .await;
    }

    let chip_spec = resolved_chip.unwrap_or_else(|| request.profile.to_target_chip_spec());
    let program_image = request.artifact.program_image_ref();
    if let Err(seg_err) = validate_artifact_for_write_backend(
        &chip_spec,
        DeviceBackendKind::OpenOcd,
        &request.artifact,
    ) {
        return finalize_early_failure(
            &request,
            record_id,
            started_at_ms,
            started.elapsed(),
            FlashStatus::Failed,
            FlashFailureKind::FlashAlgorithmOrTargetMismatch,
            seg_err,
            Vec::new(),
            record_store,
            &event_tx,
        )
        .await;
    }

    // Step 2: Acquire exclusive per-probe device lock
    emit_stage(&event_tx, FlashStage::AcquiringDevice).await;
    let operation_label = pinara_core::tr!(
        "engine.flash.op_flash_label",
        target = request
            .artifact
            .target_name
            .as_deref()
            .unwrap_or(&request.artifact.artifact_id),
        profile = request.profile.id
    );
    let _device_lease = match device_locks.try_acquire(
        &request.probe_selector,
        request.task_id,
        request.workspace_id,
        DeviceOperationKind::Flash,
        operation_label,
    ) {
        Ok(lease) => lease,
        Err(PinaraError::DeviceBusy {
            probe_label,
            active_task_id,
            active_operation,
        }) => {
            return finalize_early_failure(
                &request,
                record_id,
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
                Vec::new(),
                record_store,
                &event_tx,
            )
            .await;
        }
        Err(err) => {
            return finalize_early_failure(
                &request,
                record_id,
                started_at_ms,
                started.elapsed(),
                FlashStatus::Failed,
                FlashFailureKind::Unknown,
                err.to_string(),
                Vec::new(),
                record_store,
                &event_tx,
            )
            .await;
        }
    };

    // Step 3: Build validated OpenOCD command plan (requiring bound `-s <scripts_dir>` & program image path)
    let search_dirs = match crate::tools::resolve_bound_openocd_search_dirs(
        &request.openocd_executable,
        bound_scripts_dir.as_deref(),
        &request.extra_search_dirs,
    ) {
        Ok(dirs) => dirs,
        Err(msg) => {
            return finalize_early_failure(
                &request,
                record_id,
                started_at_ms,
                started.elapsed(),
                FlashStatus::Failed,
                FlashFailureKind::TargetPowerOrConfigMismatch,
                msg,
                Vec::new(),
                record_store,
                &event_tx,
            )
            .await;
        }
    };
    let plan = match build_openocd_flash_plan_with_image(
        &request.profile,
        &request.probe_selector,
        &program_image,
        &request.options,
        None,
        &search_dirs,
    ) {
        Ok(plan) => plan,
        Err(err) => {
            return finalize_early_failure(
                &request,
                record_id,
                started_at_ms,
                started.elapsed(),
                FlashStatus::Failed,
                FlashFailureKind::TargetPowerOrConfigMismatch,
                err.to_string(),
                Vec::new(),
                record_store,
                &event_tx,
            )
            .await;
        }
    };

    // Step 4-7: Connect probe, program, verify, reset via ProcessRunner
    emit_stage(&event_tx, FlashStage::ConnectingProbe).await;

    let working_dir = if request.workspace_root.is_dir() {
        strip_windows_verbatim_prefix(&request.workspace_root)
    } else {
        std::env::temp_dir()
    };

    let mut proc_req = ProcessRequest::new(
        request.task_id,
        request.openocd_executable.as_os_str().to_os_string(),
        working_dir,
    );
    proc_req.workspace_id = request.workspace_id;
    proc_req.workspace_epoch = request.workspace_epoch;
    proc_req.args = plan.args.iter().map(OsString::from).collect();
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

    let runner = ProcessRunner::new();
    let proc_result = runner.run(proc_req, cancel.clone(), Some(chunk_tx)).await;
    let dropped_log_chunks = log_forwarder.await.unwrap_or(0);

    // Combine stdout + stderr (OpenOCD emits most Info/Warn/Error lines on stderr).
    let combined_text = combine_process_output(&proc_result);
    let parsed = parse_openocd_output(&combined_text);
    let (backend_log_tail, backend_log_truncated) =
        tail_lines(&combined_text, DEFAULT_FLASH_LOG_TAIL_LINES);

    let (status, failure_kind, failure_message, program_outcome, verify_outcome, reset_outcome) =
        evaluate_openocd_flash_result(&proc_result, &parsed, &request.options, &combined_text);

    // Step 8: Persist FlashRecord and emit Finished
    emit_stage(&event_tx, FlashStage::RecordingResult).await;

    let finished_at_ms = current_unix_ms();
    let record = FlashRecord {
        schema_version: FLASH_RECORD_SCHEMA_VERSION,
        record_id,
        task_id: request.task_id.0,
        workspace_root: strip_windows_verbatim_prefix(&request.workspace_root),
        artifact_id: request.artifact.artifact_id.clone(),
        snapshot_elf_path: strip_windows_verbatim_prefix(&request.artifact.snapshot_elf_path),
        elf_sha256: request.artifact.elf_sha256.clone(),
        elf_byte_len: request.artifact.elf_byte_len,
        profile_id: request.profile.id.clone(),
        profile_display_name: request.profile.display_name.clone(),
        support_tier: request.profile.support_tier,
        probe_identity: ProbeIdentity {
            probe_kind: request.probe_selector.probe_kind,
            requested_serial: request.probe_selector.normalized_serial(),
            firmware_version: parsed.probe_firmware.clone(),
            vid_pid: parsed.probe_vid_pid.clone(),
        },
        openocd_path: strip_windows_verbatim_prefix(&request.openocd_executable),
        openocd_args: plan.args,
        backend_kind: DeviceBackendKind::OpenOcd,
        chip_id: Some(chip_spec.chip_id),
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
        finished_at_ms,
        duration_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
        status,
        failure_kind,
        failure_message,
        program_outcome,
        verify_outcome,
        reset_outcome,
        observed_voltage_v: parsed.target_voltage_v,
        observed_device_id: parsed.device_id.clone(),
        observed_flash_size_kib: parsed.flash_size_kib,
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
        parsed_output: parsed,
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

/// Halts the target, checks Flash bank 0 and resumes execution while honoring
/// `DeviceLockRegistry`, cancellation, timeout, and Windows Job Object cleanup.
pub async fn run_openocd_probe_check(
    request: ProbeCheckRequest,
    device_locks: &DeviceLockRegistry,
    cancel: CancelToken,
) -> ProbeCheckOutcome {
    run_openocd_probe_check_with_scripts(request, None, device_locks, cancel).await
}

/// Executes an explicit read-only SWD target probe with unified `-s <scripts_dir>` binding precedence.
pub async fn run_openocd_probe_check_with_scripts(
    request: ProbeCheckRequest,
    bound_scripts_dir: Option<PathBuf>,
    device_locks: &DeviceLockRegistry,
    cancel: CancelToken,
) -> ProbeCheckOutcome {
    let started = Instant::now();

    if cancel.is_cancelled() {
        return ProbeCheckOutcome {
            task_id: request.task_id,
            workspace_id: request.workspace_id,
            workspace_epoch: request.workspace_epoch,
            connected: false,
            failure_kind: Some(FlashFailureKind::Cancelled),
            failure_message: Some(
                pinara_core::tr!("engine.flash.probe_check_cancelled").to_string(),
            ),
            parsed_output: ParsedOpenOcdOutput::default(),
            process_result: None,
            duration_ms: started.elapsed().as_millis() as u64,
        };
    }

    let _lease = match device_locks.try_acquire(
        &request.probe_selector,
        request.task_id,
        request.workspace_id,
        DeviceOperationKind::ProbeCheck,
        pinara_core::tr!(
            "engine.flash.op_probe_check_label",
            profile = request.profile.id
        ),
    ) {
        Ok(lease) => lease,
        Err(PinaraError::DeviceBusy {
            probe_label,
            active_task_id,
            active_operation,
        }) => {
            return ProbeCheckOutcome {
                task_id: request.task_id,
                workspace_id: request.workspace_id,
                workspace_epoch: request.workspace_epoch,
                connected: false,
                failure_kind: Some(FlashFailureKind::ProbeBusy),
                failure_message: Some(pinara_core::tr!(
                    "engine.flash.probe_busy_check",
                    probe = probe_label,
                    task_id = active_task_id,
                    operation = active_operation
                )),
                parsed_output: ParsedOpenOcdOutput::default(),
                process_result: None,
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }
        Err(err) => {
            return ProbeCheckOutcome {
                task_id: request.task_id,
                workspace_id: request.workspace_id,
                workspace_epoch: request.workspace_epoch,
                connected: false,
                failure_kind: Some(FlashFailureKind::Unknown),
                failure_message: Some(err.to_string()),
                parsed_output: ParsedOpenOcdOutput::default(),
                process_result: None,
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }
    };

    let merged_dirs = match crate::tools::resolve_bound_openocd_search_dirs(
        &request.openocd_executable,
        bound_scripts_dir.as_deref(),
        &request.extra_search_dirs,
    ) {
        Ok(dirs) => dirs,
        Err(msg) => {
            return ProbeCheckOutcome {
                task_id: request.task_id,
                workspace_id: request.workspace_id,
                workspace_epoch: request.workspace_epoch,
                connected: false,
                failure_kind: Some(FlashFailureKind::TargetPowerOrConfigMismatch),
                failure_message: Some(msg),
                parsed_output: ParsedOpenOcdOutput::default(),
                process_result: None,
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }
    };
    let plan =
        match build_openocd_probe_plan(&request.profile, &request.probe_selector, &merged_dirs) {
            Ok(plan) => plan,
            Err(err) => {
                return ProbeCheckOutcome {
                    task_id: request.task_id,
                    workspace_id: request.workspace_id,
                    workspace_epoch: request.workspace_epoch,
                    connected: false,
                    failure_kind: Some(FlashFailureKind::TargetPowerOrConfigMismatch),
                    failure_message: Some(err.to_string()),
                    parsed_output: ParsedOpenOcdOutput::default(),
                    process_result: None,
                    duration_ms: started.elapsed().as_millis() as u64,
                };
            }
        };

    let working_dir = if request.working_dir.is_dir() {
        strip_windows_verbatim_prefix(&request.working_dir)
    } else {
        std::env::temp_dir()
    };

    let mut proc_req = ProcessRequest::new(
        request.task_id,
        request.openocd_executable.as_os_str().to_os_string(),
        working_dir,
    );
    proc_req.workspace_id = request.workspace_id;
    proc_req.workspace_epoch = request.workspace_epoch;
    proc_req.args = plan.args.iter().map(OsString::from).collect();
    let timeout_secs = if request.timeout_secs == 0 {
        DEFAULT_PROBE_CHECK_TIMEOUT_SECS
    } else {
        request.timeout_secs
    };
    proc_req.timeout_policy = TimeoutPolicy {
        wall_timeout: Some(Duration::from_secs(timeout_secs)),
        kill_grace_period: Duration::from_millis(1500),
    };
    proc_req.output_limits = OutputLimits {
        max_stdout_bytes: 512 * 1024,
        max_stderr_bytes: 512 * 1024,
    };

    let proc_result = ProcessRunner::new().run(proc_req, cancel, None).await;
    let combined = combine_process_output(&proc_result);
    let parsed = parse_openocd_output(&combined);

    let (connected, failure_kind, failure_message) = match &proc_result.status {
        ProcessExitStatus::Exited(0)
            if parsed.device_id.is_some() || parsed.swd_dpidr.is_some() =>
        {
            (true, None, None)
        }
        ProcessExitStatus::Exited(0) => (
            false,
            Some(FlashFailureKind::SwdConnectionFailed),
            Some(pinara_core::tr!("engine.flash.probe_exit_zero_no_target_id").to_string()),
        ),
        ProcessExitStatus::Cancelled => (
            false,
            Some(FlashFailureKind::Cancelled),
            Some(pinara_core::tr!("engine.flash.probe_check_cancelled").to_string()),
        ),
        ProcessExitStatus::TimedOut => (
            false,
            Some(FlashFailureKind::TimedOut),
            Some(pinara_core::tr!(
                "engine.flash.probe_check_timeout",
                secs = timeout_secs
            )),
        ),
        ProcessExitStatus::SpawnFailed(msg) => (
            false,
            Some(FlashFailureKind::Unknown),
            Some(pinara_core::tr!(
                "engine.flash.openocd_spawn_failed",
                err = msg
            )),
        ),
        ProcessExitStatus::Terminated => (
            false,
            Some(FlashFailureKind::Unknown),
            Some(pinara_core::tr!("engine.flash.openocd_terminated").to_string()),
        ),
        ProcessExitStatus::Exited(code) => {
            let kind = classify_flash_failure(&combined, &parsed);
            (
                false,
                Some(kind),
                Some(pinara_core::tr!(
                    "engine.flash.openocd_exit_code",
                    kind = kind.label(),
                    code = code
                )),
            )
        }
    };

    ProbeCheckOutcome {
        task_id: request.task_id,
        workspace_id: request.workspace_id,
        workspace_epoch: request.workspace_epoch,
        connected,
        failure_kind,
        failure_message,
        parsed_output: parsed,
        process_result: Some(proc_result),
        duration_ms: started.elapsed().as_millis() as u64,
    }
}

pub(crate) async fn verify_artifact_snapshot(artifact: &BuildArtifact) -> Result<(), String> {
    let path = artifact.snapshot_elf_path.clone();
    let expected_sha = artifact.elf_sha256.clone();
    let expected_len = artifact.elf_byte_len;
    let separate_image = artifact.program_image.clone();

    tokio::task::spawn_blocking(move || {
        let bytes = crate::persistence::read_file_bounded_sync(
            &path,
            crate::persistence::MAX_ARTIFACT_ELF_BYTES,
            None,
            None,
        )
        .map_err(|err| {
            pinara_core::tr!(
                "engine.flash.snapshot_elf_unreadable",
                path = path.display(),
                err = err
            )
        })?;
        let actual_len = bytes.len() as u64;
        if actual_len != expected_len {
            return Err(pinara_core::tr!(
                "engine.flash.snapshot_size_mismatch",
                expected = expected_len,
                actual = actual_len
            ));
        }
        let actual_sha = sha256_hex(&bytes);
        if !actual_sha.eq_ignore_ascii_case(&expected_sha) {
            return Err(pinara_core::tr!(
                "engine.flash.snapshot_sha256_mismatch",
                expected = expected_sha,
                actual = actual_sha
            ));
        }
        let header = parse_elf_header_bytes(&bytes).ok_or_else(|| {
            pinara_core::tr!("engine.flash.snapshot_invalid_elf", path = path.display())
        })?;
        if header.is_64bit || header.machine != 40 {
            return Err(pinara_core::tr!(
                "engine.flash.snapshot_not_arm32",
                machine = header.machine,
                name = header.machine_name
            ));
        }
        if let Some(img) = separate_image {
            img.validate_meta()?;
            let img_bytes = crate::persistence::read_file_bounded_sync(
                &img.snapshot_image_path,
                crate::persistence::MAX_FLASH_IMAGE_BYTES,
                None,
                None,
            )
            .map_err(|err| {
                pinara_core::tr!(
                    "engine.flash.snapshot_program_image_unreadable",
                    path = img.snapshot_image_path.display(),
                    err = err
                )
            })?;
            let img_len = img_bytes.len() as u64;
            if img_len != img.image_byte_len {
                return Err(pinara_core::tr!(
                    "engine.flash.snapshot_program_image_size_mismatch",
                    expected = img.image_byte_len,
                    actual = img_len
                ));
            }
            let img_sha = sha256_hex(&img_bytes);
            if !img_sha.eq_ignore_ascii_case(&img.image_sha256) {
                return Err(pinara_core::tr!(
                    "engine.flash.snapshot_program_image_sha256_mismatch",
                    expected = img.image_sha256,
                    actual = img_sha
                ));
            }
            validate_flash_image_bytes(img.format, img.base_address, &img_bytes)?;
        }
        Ok(())
    })
    .await
    .map_err(|err| pinara_core::tr!("engine.flash.snapshot_verify_task_failed", err = err))?
}

#[allow(clippy::too_many_arguments)]
async fn finalize_early_failure(
    request: &FlashRequest,
    record_id: String,
    started_at_ms: u64,
    elapsed: Duration,
    status: FlashStatus,
    failure_kind: FlashFailureKind,
    failure_message: String,
    openocd_args: Vec<String>,
    record_store: Option<&FlashRecordStore>,
    event_tx: &Option<mpsc::Sender<FlashEvent>>,
) -> FlashRunOutcome {
    emit_stage(event_tx, FlashStage::RecordingResult).await;

    let record = FlashRecord {
        schema_version: FLASH_RECORD_SCHEMA_VERSION,
        record_id,
        task_id: request.task_id.0,
        workspace_root: strip_windows_verbatim_prefix(&request.workspace_root),
        artifact_id: request.artifact.artifact_id.clone(),
        snapshot_elf_path: strip_windows_verbatim_prefix(&request.artifact.snapshot_elf_path),
        elf_sha256: request.artifact.elf_sha256.clone(),
        elf_byte_len: request.artifact.elf_byte_len,
        profile_id: request.profile.id.clone(),
        profile_display_name: request.profile.display_name.clone(),
        support_tier: request.profile.support_tier,
        probe_identity: ProbeIdentity {
            probe_kind: request.probe_selector.probe_kind,
            requested_serial: request.probe_selector.normalized_serial(),
            firmware_version: None,
            vid_pid: None,
        },
        openocd_path: strip_windows_verbatim_prefix(&request.openocd_executable),
        openocd_args,
        backend_kind: DeviceBackendKind::OpenOcd,
        chip_id: Some(request.profile.to_target_chip_spec().chip_id),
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

fn evaluate_openocd_flash_result(
    proc_result: &ProcessResult,
    parsed: &ParsedOpenOcdOutput,
    options: &FlashOptions,
    combined_output: &str,
) -> (
    FlashStatus,
    Option<FlashFailureKind>,
    Option<String>,
    FlashStepOutcome,
    FlashStepOutcome,
    FlashStepOutcome,
) {
    let program_outcome = if parsed.programming_failed {
        FlashStepOutcome::Failed
    } else if parsed.programming_finished {
        FlashStepOutcome::Succeeded
    } else if parsed.programming_started {
        FlashStepOutcome::Failed
    } else {
        FlashStepOutcome::NotAttempted
    };

    let verify_outcome = if !options.verify {
        FlashStepOutcome::Skipped
    } else if parsed.verify_failed {
        FlashStepOutcome::Failed
    } else if parsed.verified_ok {
        FlashStepOutcome::Succeeded
    } else if parsed.verify_started {
        FlashStepOutcome::Failed
    } else {
        FlashStepOutcome::NotAttempted
    };

    let reset_outcome = if !options.reset_and_run {
        FlashStepOutcome::Skipped
    } else if parsed.reset_triggered && !parsed.reset_failed {
        FlashStepOutcome::Succeeded
    } else if parsed.reset_failed {
        FlashStepOutcome::Failed
    } else {
        FlashStepOutcome::NotAttempted
    };

    match &proc_result.status {
        ProcessExitStatus::Cancelled => (
            FlashStatus::Cancelled,
            Some(FlashFailureKind::Cancelled),
            Some(pinara_core::tr!("engine.flash.flash_cancelled_terminated").to_string()),
            program_outcome,
            verify_outcome,
            reset_outcome,
        ),
        ProcessExitStatus::TimedOut => (
            FlashStatus::TimedOut,
            Some(FlashFailureKind::TimedOut),
            Some(pinara_core::tr!(
                "engine.flash.flash_timeout_terminated",
                secs = options.timeout_secs
            )),
            program_outcome,
            verify_outcome,
            reset_outcome,
        ),
        ProcessExitStatus::SpawnFailed(msg) => (
            FlashStatus::Failed,
            Some(FlashFailureKind::Unknown),
            Some(pinara_core::tr!(
                "engine.flash.openocd_exec_spawn_failed",
                err = msg
            )),
            FlashStepOutcome::NotAttempted,
            verify_outcome,
            reset_outcome,
        ),
        ProcessExitStatus::Terminated => (
            FlashStatus::Failed,
            Some(FlashFailureKind::Unknown),
            Some(pinara_core::tr!("engine.flash.openocd_terminated").to_string()),
            program_outcome,
            verify_outcome,
            reset_outcome,
        ),
        ProcessExitStatus::Exited(0) => {
            // Explicit failures take precedence even when success/progress markers were emitted.
            let explicit_failure = if parsed.programming_failed {
                Some(FlashFailureKind::ProgramWriteFailed)
            } else if parsed.verify_failed {
                Some(FlashFailureKind::VerifyFailed)
            } else if parsed.reset_failed {
                Some(FlashFailureKind::ResetFailed)
            } else {
                None
            };
            if let Some(kind) = explicit_failure {
                let message = kind.label().to_string();
                return (
                    FlashStatus::Failed,
                    Some(kind),
                    Some(message),
                    program_outcome,
                    verify_outcome,
                    reset_outcome,
                );
            }
            if !parsed.programming_finished {
                return (
                    FlashStatus::Failed,
                    Some(FlashFailureKind::ProgramWriteFailed),
                    Some(
                        pinara_core::tr!("engine.flash.flash_missing_program_finished").to_string(),
                    ),
                    FlashStepOutcome::Failed,
                    verify_outcome,
                    reset_outcome,
                );
            }
            if options.verify && !parsed.verified_ok {
                return (
                    FlashStatus::Failed,
                    Some(FlashFailureKind::VerifyFailed),
                    Some(pinara_core::tr!("engine.flash.flash_missing_verified_ok").to_string()),
                    program_outcome,
                    FlashStepOutcome::Failed,
                    reset_outcome,
                );
            }
            if options.reset_and_run && !parsed.reset_triggered {
                return (
                    FlashStatus::Failed,
                    Some(FlashFailureKind::ResetFailed),
                    Some(pinara_core::tr!("engine.flash.flash_missing_reset_marker").to_string()),
                    program_outcome,
                    verify_outcome,
                    FlashStepOutcome::Failed,
                );
            }
            (
                FlashStatus::Succeeded,
                None,
                None,
                program_outcome,
                verify_outcome,
                reset_outcome,
            )
        }
        ProcessExitStatus::Exited(code) => {
            let kind = classify_flash_failure(combined_output, parsed);
            let msg = pinara_core::tr!(
                "engine.flash.openocd_exit_code",
                kind = kind.label(),
                code = code
            );
            (
                FlashStatus::Failed,
                Some(kind),
                Some(msg),
                program_outcome,
                verify_outcome,
                reset_outcome,
            )
        }
    }
}

pub(super) async fn forward_openocd_logs_and_stages(
    mut chunk_rx: mpsc::Receiver<ProcessOutputChunk>,
    event_tx: Option<mpsc::Sender<FlashEvent>>,
    log_tx: Option<mpsc::Sender<FlashLogBatch>>,
) -> u64 {
    let mut current_stage = FlashStage::ConnectingProbe;
    let mut pending: Vec<FlashLogChunk> = Vec::new();
    let mut dropped: u64 = 0;
    let mut stdout_line_buf = String::new();
    let mut stderr_line_buf = String::new();
    let mut ticker = tokio::time::interval(DEFAULT_FLASH_LOG_BATCH_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            maybe_chunk = chunk_rx.recv() => {
                match maybe_chunk {
                    Some(chunk) => {
                        let line_buf = match chunk.stream {
                            OutputStream::Stdout => &mut stdout_line_buf,
                            OutputStream::Stderr => &mut stderr_line_buf,
                        };
                        let transitions =
                            extract_stage_transitions(line_buf, &chunk.text_lossy, &mut current_stage);
                        for next_stage in transitions {
                            emit_stage(&event_tx, next_stage).await;
                        }
                        if log_tx.is_some() {
                            pending.push(FlashLogChunk {
                                stage: current_stage,
                                stream: chunk.stream,
                                text_lossy: chunk.text_lossy,
                                timestamp_ms: current_unix_ms(),
                            });
                            if pending.len() >= DEFAULT_FLASH_LOG_BATCH_MAX_CHUNKS {
                                flush_log_batch(&log_tx, &mut pending, &mut dropped);
                            }
                        }
                    }
                    None => {
                        for leftover in [&stdout_line_buf, &stderr_line_buf] {
                            if let Some(next_stage) = detect_line_stage_transition(leftover, current_stage) {
                                current_stage = next_stage;
                                emit_stage(&event_tx, current_stage).await;
                            }
                        }
                        flush_log_batch(&log_tx, &mut pending, &mut dropped);
                        break;
                    }
                }
            }
            _ = ticker.tick() => {
                if !pending.is_empty() {
                    flush_log_batch(&log_tx, &mut pending, &mut dropped);
                }
            }
        }
    }

    dropped
}

fn extract_stage_transitions(
    line_buf: &mut String,
    chunk: &str,
    current: &mut FlashStage,
) -> Vec<FlashStage> {
    const MAX_LINE_BUF_BYTES: usize = 4096;
    line_buf.push_str(chunk);

    let mut transitions = Vec::new();
    while let Some(newline_idx) = line_buf.find('\n') {
        let line = &line_buf[..newline_idx];
        if let Some(next_stage) = detect_line_stage_transition(line, *current) {
            *current = next_stage;
            transitions.push(next_stage);
        }
        line_buf.drain(..=newline_idx);
    }

    if line_buf.len() > MAX_LINE_BUF_BYTES {
        let keep_from = line_buf
            .char_indices()
            .rev()
            .find(|(idx, _)| line_buf.len() - *idx <= 512)
            .map(|(idx, _)| idx)
            .unwrap_or(0);
        line_buf.drain(..keep_from);
    }

    transitions
}

fn detect_line_stage_transition(line: &str, current: FlashStage) -> Option<FlashStage> {
    if line.contains("** Programming Started **") && current == FlashStage::ConnectingProbe {
        Some(FlashStage::Programming)
    } else if line.contains("** Verify Started **")
        && matches!(
            current,
            FlashStage::ConnectingProbe | FlashStage::Programming
        )
    {
        Some(FlashStage::VerifyingFlash)
    } else if line.contains("** Resetting Target **")
        && matches!(
            current,
            FlashStage::ConnectingProbe | FlashStage::Programming | FlashStage::VerifyingFlash
        )
    {
        Some(FlashStage::ResettingTarget)
    } else {
        None
    }
}

fn flush_log_batch(
    log_tx: &Option<mpsc::Sender<FlashLogBatch>>,
    pending: &mut Vec<FlashLogChunk>,
    dropped: &mut u64,
) {
    let Some(tx) = log_tx else {
        pending.clear();
        return;
    };
    if pending.is_empty() {
        return;
    }
    let chunks = std::mem::take(pending);
    let count = chunks.len() as u64;
    let batch = FlashLogBatch {
        chunks,
        dropped_chunks: *dropped,
    };
    if tx.try_send(batch).is_err() {
        *dropped = dropped.saturating_add(count);
    }
}

pub(super) async fn emit_stage(event_tx: &Option<mpsc::Sender<FlashEvent>>, stage: FlashStage) {
    if let Some(tx) = event_tx {
        let _ = tx.send(FlashEvent::StageChanged(stage)).await;
    }
}

pub(super) async fn persist_flash_record(
    record_store: Option<&FlashRecordStore>,
    record: &FlashRecord,
) -> (Option<PathBuf>, Option<String>) {
    let Some(store) = record_store.cloned() else {
        return (None, None);
    };
    let rec = record.clone();
    match tokio::task::spawn_blocking(move || store.save_sync(&rec)).await {
        Ok(Ok(path)) => (Some(path), None),
        Ok(Err(err)) => (
            None,
            Some(pinara_core::tr!(
                "engine.flash.save_flash_record_failed",
                err = err
            )),
        ),
        Err(err) => (
            None,
            Some(pinara_core::tr!(
                "engine.flash.save_flash_record_task_failed",
                err = err
            )),
        ),
    }
}

pub(super) fn combine_process_output(result: &ProcessResult) -> String {
    let mut combined = String::new();
    if !result.stdout.is_empty() {
        combined.push_str(&String::from_utf8_lossy(&result.stdout));
        if !combined.ends_with('\n') {
            combined.push('\n');
        }
    }
    if !result.stderr.is_empty() {
        combined.push_str(&String::from_utf8_lossy(&result.stderr));
    }
    combined
}

pub(super) fn tail_lines(text: &str, max_lines: usize) -> (Vec<String>, bool) {
    let lines: Vec<String> = text
        .lines()
        .map(|line| line.trim_end_matches('\r').to_string())
        .collect();
    if lines.len() <= max_lines {
        (lines, false)
    } else {
        let start = lines.len() - max_lines;
        (lines[start..].to_vec(), true)
    }
}

pub(super) fn next_flash_record_id(started_at_ms: u64, task_id: TaskId) -> String {
    let seq = FLASH_RECORD_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("flash-{started_at_ms}-{}-{seq}", task_id.0)
}
