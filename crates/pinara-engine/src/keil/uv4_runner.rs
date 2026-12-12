use std::ffi::OsString;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use pinara_core::{
    BuildFailureKind, BuildLogStream, BuildRunSummary, BuildStage, BuildStatus,
    BuildTargetIdentity, DiagnosticCollection, DiagnosticToolchainHint, DiagnosticsSummary,
    ElfFormatSummary, FilePathKey, KeilCompilerKind, KeilOutputKind, PinaraError,
    ProcessExitStatus, ProcessRequest, ProcessResult, SourceStateSummary, format_keil_version_code,
    keil_version_codes_compatible, parse_build_diagnostics_with_hint, parse_elf_header_bytes,
    parse_uv4_compiler_banner, sha256_hex, strip_windows_verbatim_prefix,
};
use tokio::sync::{mpsc, oneshot};

use super::KeilBuildRequest;
use crate::cmake::{
    BuildDirLockRegistry, BuildEvent, BuildLogBatch, BuildLogChunk, BuildRunOutcome,
    DEFAULT_LOG_BATCH_MAX_CHUNKS,
};
use crate::persistence::{ArtifactCaptureInput, current_unix_ms};
use crate::process::{CancelToken, ProcessRunner};

/// Default wall-clock timeout for a Keil build.
pub const DEFAULT_KEIL_BUILD_TIMEOUT: Duration = Duration::from_secs(600);

/// Exact Keil `UV4.exe` CLI exit-code classification (§3.2.1 #2 & Red Line #2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Uv4ExitVerdict {
    /// Exit code `0`: 0 Errors, 0 Warnings.
    Succeeded,
    /// Exit code `1`: Warnings only — build SUCCEEDED and `.axf` must be captured!
    SucceededWithWarnings,
    /// Exit code `2`: Compile or link errors.
    Errors,
    /// Exit code `3`: Fatal errors.
    FatalErrors,
    /// Exit code `11`: Cannot open project file.
    CannotOpenProject,
    /// Exit code `12`: Device not found in local CMSIS-Packs / DFP.
    DeviceNotFound,
    /// Exit code `13`: Error writing project / temporary files.
    ErrorWritingProject,
    /// Exit code `15`: Error reading `.uvprojx` XML.
    XmlReadError,
    /// Exit code `20`: Toolchain invocation or local license error.
    ToolchainOrLicenseError,
    /// Any other non-zero exit code.
    UnknownFailure(i32),
}

impl Uv4ExitVerdict {
    pub const fn is_success(&self) -> bool {
        matches!(self, Self::Succeeded | Self::SucceededWithWarnings)
    }
}

/// Maps `UV4.exe` exit code strictly according to Keil µVision CLI specification (§3.2.1 #2).
/// Never treats exit code `1` (warnings only) as a build failure.
pub const fn map_uv4_exit_code(code: i32) -> Uv4ExitVerdict {
    match code {
        0 => Uv4ExitVerdict::Succeeded,
        1 => Uv4ExitVerdict::SucceededWithWarnings,
        2 => Uv4ExitVerdict::Errors,
        3 => Uv4ExitVerdict::FatalErrors,
        11 => Uv4ExitVerdict::CannotOpenProject,
        12 => Uv4ExitVerdict::DeviceNotFound,
        13 => Uv4ExitVerdict::ErrorWritingProject,
        15 => Uv4ExitVerdict::XmlReadError,
        20 => Uv4ExitVerdict::ToolchainOrLicenseError,
        other => Uv4ExitVerdict::UnknownFailure(other),
    }
}

/// Extracts the compiler banner/version line reported inside a `UV4 -o` build log, if present.
pub fn detect_uv4_invoked_compiler_line(log_text: &str) -> Option<String> {
    for line in log_text.lines().take(60) {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("*** using compiler")
            || lower.starts_with("c compiler:")
            || lower.contains("armclang.exe")
            || lower.contains("armcc.exe")
        {
            return Some(trimmed.to_string());
        }
    }
    None
}

/// Re-reads the on-disk `.uvprojx` file right before starting a Keil build so external µVision
/// edits (e.g. changing `<OutputDirectory>` or `<OutputName>` while an old `.axf` remains in the
/// previous output directory) are frozen accurately for this run (§3.2.1 & P1-3).
pub(crate) async fn refresh_keil_request_from_disk(
    request: &KeilBuildRequest,
) -> Result<KeilBuildRequest, String> {
    let clean_ws = strip_windows_verbatim_prefix(&request.workspace_root);
    let uvprojx_abs = clean_ws.join(&request.project.project_file);
    let bytes = tokio::fs::read(&uvprojx_abs).await.map_err(|err| {
        pinara_core::tr!(
            "engine.providers.keil_reparse_failed_before_build",
            path = uvprojx_abs.display(),
            err = err
        )
    })?;
    let fresh_project =
        pinara_core::parse_uvprojx_bytes(&bytes, request.project.project_file.clone()).map_err(
            |err| {
                pinara_core::tr!(
                    "engine.providers.keil_reparse_failed_before_build",
                    path = uvprojx_abs.display(),
                    err = err
                )
            },
        )?;
    let Some(fresh_target) = fresh_project
        .find_target(&request.target.target_name)
        .cloned()
    else {
        return Err(pinara_core::tr!(
            "engine.providers.keil_target_missing_on_disk",
            path = uvprojx_abs.display(),
            target = &request.target.target_name
        ));
    };
    let mut refreshed = request.clone();
    refreshed.project = fresh_project;
    refreshed.target = fresh_target;
    Ok(refreshed)
}

/// Executes a trusted Keil `.uvprojx` build via `UV4.exe -b` (or `-r` on clean rebuild),
/// streaming `-o <temp_log>` at ~20 Hz, enforcing Red Line #2 exit-code & `.axf` capture rules,
/// and resolving Keil `AC5`/`AC6`/`armlink` diagnostics.
pub async fn run_keil_uv4_pipeline(
    request: KeilBuildRequest,
    lock_registry: BuildDirLockRegistry,
    cancel: CancelToken,
    event_tx: mpsc::UnboundedSender<BuildEvent>,
    log_tx: mpsc::Sender<BuildLogBatch>,
) -> BuildRunOutcome {
    let outcome =
        run_keil_uv4_pipeline_inner(&request, lock_registry, cancel, &event_tx, log_tx).await;
    let _ = event_tx.send(BuildEvent::Finished(Box::new(outcome.clone())));
    outcome
}

async fn run_keil_uv4_pipeline_inner(
    request: &KeilBuildRequest,
    lock_registry: BuildDirLockRegistry,
    cancel: CancelToken,
    event_tx: &mpsc::UnboundedSender<BuildEvent>,
    log_tx: mpsc::Sender<BuildLogBatch>,
) -> BuildRunOutcome {
    let started_wall_ms = current_unix_ms();
    let started_mono = Instant::now();
    let clean_ws = strip_windows_verbatim_prefix(&request.workspace_root);
    let uvprojx_abs = clean_ws.join(&request.project.project_file);
    let uvprojx_dir = uvprojx_abs
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| clean_ws.clone());
    let output_dir_abs = request.target.resolve_output_dir_abs_path(&uvprojx_dir);
    let identity =
        BuildTargetIdentity::for_keil(&request.project.project_file, &request.target.target_name);

    let emit_phase = |stage: BuildStage| {
        let _ = event_tx.send(BuildEvent::PhaseChanged(stage));
    };
    let emit_sys_log = |stage: BuildStage, text: String| {
        let _ = log_tx.try_send(BuildLogBatch {
            chunks: vec![BuildLogChunk {
                stage,
                stream: BuildLogStream::System,
                text_lossy: text,
                timestamp_ms: current_unix_ms(),
            }],
            dropped_chunks: 0,
        });
    };

    emit_phase(BuildStage::Preflight);

    if !request.trust_state.is_trusted() {
        let headline = pinara_core::tr!("engine.providers.err_workspace_untrusted").to_string();
        emit_sys_log(BuildStage::Preflight, headline.clone());
        return make_keil_failure(
            request,
            identity,
            output_dir_abs,
            BuildFailureKind::ConfigureFailed,
            headline,
            started_wall_ms,
            started_mono,
            String::new(),
            None,
            None,
            DiagnosticCollection::default(),
            0,
        );
    }

    let Some(uv4_exe) = request
        .toolchains
        .uv4_executable
        .as_ref()
        .filter(|p| p.is_file())
        .cloned()
    else {
        let headline = pinara_core::tr!("engine.providers.uv4_missing_executable").to_string();
        emit_sys_log(BuildStage::Preflight, headline.clone());
        return make_keil_failure(
            request,
            identity,
            output_dir_abs,
            BuildFailureKind::ConfigureFailed,
            headline,
            started_wall_ms,
            started_mono,
            String::new(),
            None,
            None,
            DiagnosticCollection::default(),
            0,
        );
    };

    if cancel.is_cancelled() {
        return make_keil_interrupted(
            request,
            identity,
            output_dir_abs,
            BuildStatus::Cancelled {
                stage: BuildStage::Preflight,
            },
            started_wall_ms,
            started_mono,
            String::new(),
            None,
            0,
        );
    }

    let refreshed = match refresh_keil_request_from_disk(request).await {
        Ok(r) => r,
        Err(headline) => {
            emit_sys_log(BuildStage::Preflight, headline.clone());
            return make_keil_failure(
                request,
                identity,
                output_dir_abs,
                BuildFailureKind::ConfigureFailed,
                headline,
                started_wall_ms,
                started_mono,
                String::new(),
                None,
                None,
                DiagnosticCollection::default(),
                0,
            );
        }
    };
    let request = &refreshed;
    let uvprojx_abs = clean_ws.join(&request.project.project_file);
    let uvprojx_dir = uvprojx_abs
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| clean_ws.clone());
    let output_dir_abs = request.target.resolve_output_dir_abs_path(&uvprojx_dir);
    let identity =
        BuildTargetIdentity::for_keil(&request.project.project_file, &request.target.target_name);

    let _dir_guard = match lock_registry.try_acquire(
        &output_dir_abs,
        request.task_id,
        format!(
            "Keil {} ({})",
            request.action.label(),
            request.target.target_name
        ),
    ) {
        Ok(g) => g,
        Err(PinaraError::BuildDirBusy {
            active_task_id,
            active_operation,
            ..
        }) => {
            let headline = pinara_core::tr!(
                "engine.cmake.build_dir_busy",
                build_dir = output_dir_abs.display(),
                task_id = active_task_id,
                operation = active_operation
            );
            emit_sys_log(BuildStage::Preflight, headline.clone());
            return make_keil_failure(
                request,
                identity,
                output_dir_abs,
                BuildFailureKind::BuildDirBusy,
                headline,
                started_wall_ms,
                started_mono,
                String::new(),
                None,
                None,
                DiagnosticCollection::default(),
                0,
            );
        }
        Err(err) => {
            return make_keil_failure(
                request,
                identity,
                output_dir_abs,
                BuildFailureKind::ConfigureFailed,
                err.to_string(),
                started_wall_ms,
                started_mono,
                String::new(),
                None,
                None,
                DiagnosticCollection::default(),
                0,
            );
        }
    };

    let expected_artifact_abs = request.target.resolve_artifact_abs_path(&uvprojx_dir);
    let pre_build_mtime = std::fs::metadata(&expected_artifact_abs)
        .ok()
        .and_then(|m| m.modified().ok());
    let pre_build_flash_img = crate::cmake::build::inspect_pre_build_flash_image(
        request.flash_config.as_ref(),
        &clean_ws,
        &output_dir_abs,
        cancel.clone(),
        started_mono.checked_add(request.build_timeout),
    )
    .await;

    // Prepare isolated temporary log file for `UV4.exe -o <temp_log>`
    let temp_log_path = std::env::temp_dir().join(format!(
        "pinara-uv4-{}-{}-{}.log",
        std::process::id(),
        request.task_id.0,
        started_wall_ms
    ));
    let _ = std::fs::write(&temp_log_path, b"");

    let build_flag = if request.action.clean_first() {
        "-r"
    } else {
        "-b"
    };
    let args: Vec<OsString> = vec![
        OsString::from(build_flag),
        OsString::from(&uvprojx_abs),
        OsString::from("-t"),
        OsString::from(&request.target.target_name),
        OsString::from("-j0"),
        OsString::from("-o"),
        OsString::from(&temp_log_path),
    ];
    let cmd_display = format!(
        "\"{}\" {} \"{}\" -t \"{}\" -j0 -o \"{}\"",
        uv4_exe.display(),
        build_flag,
        uvprojx_abs.display(),
        request.target.target_name,
        temp_log_path.display()
    );

    emit_phase(BuildStage::Build);
    emit_sys_log(
        BuildStage::Build,
        pinara_core::tr!(
            "engine.providers.uv4_log_start",
            task_id = request.task_id.0,
            cmd = &cmd_display,
            cwd = uvprojx_dir.display()
        ),
    );

    let mut proc_req = ProcessRequest::new(request.task_id, &uv4_exe, uvprojx_dir.clone())
        .args(args)
        .timeout(Some(request.build_timeout));
    proc_req.workspace_id = request.workspace_id;
    proc_req.workspace_epoch = request.workspace_epoch;

    let (stop_tail_tx, stop_tail_rx) = oneshot::channel::<()>();
    let tail_path = temp_log_path.clone();
    let tail_log_tx = log_tx.clone();
    let batch_interval = request.log_batch_interval.max(Duration::from_millis(20));
    let tailer_handle = tokio::spawn(async move {
        stream_uv4_log_file(tail_path, batch_interval, stop_tail_rx, tail_log_tx).await
    });

    let runner = ProcessRunner::new();
    let mut proc_res = runner.run(proc_req, cancel.clone(), None).await;
    let _ = stop_tail_tx.send(());
    let (raw_log_bytes, mut total_dropped_chunks) = tailer_handle.await.unwrap_or_default();
    let _ = std::fs::remove_file(&temp_log_path);

    // Combine `-o` log bytes with any direct stdout/stderr emitted by UV4
    let mut combined_bytes = raw_log_bytes;
    if !proc_res.stdout.is_empty() {
        if !combined_bytes.is_empty() && !combined_bytes.ends_with(b"\n") {
            combined_bytes.push(b'\n');
        }
        combined_bytes.extend_from_slice(&proc_res.stdout);
    }
    proc_res.stdout = combined_bytes.clone();

    let hint = match request.target.compiler {
        KeilCompilerKind::Ac5 => DiagnosticToolchainHint::KeilAc5,
        KeilCompilerKind::Ac6 => DiagnosticToolchainHint::KeilAc6,
    };

    // Determine exact outcome from ProcessExitStatus & UV4 exit code table
    let (exit_code_opt, verdict_opt) = match &proc_res.status {
        ProcessExitStatus::Cancelled => {
            return make_keil_interrupted(
                request,
                identity,
                output_dir_abs,
                BuildStatus::Cancelled {
                    stage: BuildStage::Build,
                },
                started_wall_ms,
                started_mono,
                cmd_display,
                Some(proc_res),
                total_dropped_chunks,
            );
        }
        ProcessExitStatus::TimedOut => {
            return make_keil_interrupted(
                request,
                identity,
                output_dir_abs,
                BuildStatus::TimedOut {
                    stage: BuildStage::Build,
                },
                started_wall_ms,
                started_mono,
                cmd_display,
                Some(proc_res),
                total_dropped_chunks,
            );
        }
        ProcessExitStatus::SpawnFailed(err) => {
            let headline = pinara_core::tr!(
                "core.build.classify_spawn_failed",
                stage = BuildStage::Build.label(),
                err = err
            );
            emit_sys_log(BuildStage::Build, headline.clone());
            return make_keil_failure(
                request,
                identity,
                output_dir_abs,
                BuildFailureKind::SpawnFailed,
                headline,
                started_wall_ms,
                started_mono,
                cmd_display,
                None,
                Some(proc_res),
                DiagnosticCollection::default(),
                total_dropped_chunks,
            );
        }
        ProcessExitStatus::Terminated => (None, None),
        ProcessExitStatus::Exited(code) => (Some(*code), Some(map_uv4_exit_code(*code))),
    };

    let build_failed = !verdict_opt.as_ref().is_some_and(Uv4ExitVerdict::is_success);
    let diagnostics = extract_keil_or_make_diagnostics(
        clean_ws.clone(),
        uvprojx_dir.clone(),
        output_dir_abs.clone(),
        &combined_bytes,
        &proc_res.stderr,
        build_failed,
        hint,
    )
    .await;

    let decoded_log = crate::platform::decode_process_output_mixed(&combined_bytes);

    // Post-run compiler family, same-family release version, and selected folder verification (§3.2.1 #2 & P2-5)
    if let Some(observed_line) = detect_uv4_invoked_compiler_line(&decoded_log)
        && let Some(banner) = parse_uv4_compiler_banner(&observed_line)
    {
        let mut drift_expectations: Vec<String> = Vec::new();
        let family_mismatch = banner
            .family
            .is_some_and(|obs_fam| obs_fam != request.target.compiler);
        if family_mismatch {
            drift_expectations.push(request.target.compiler.badge_label().to_string());
        } else {
            // 1. Check same-family `<pCCUsed>` version drift (e.g. `<pCCUsed>` declares AC6 6.24 while UV4 invoked AC6 6.19)
            if let (Some(expected_pcc_code), Some(obs_code)) =
                (request.target.pcc_used_version_code(), banner.version_code)
                && !keil_version_codes_compatible(
                    expected_pcc_code,
                    obs_code,
                    request.target.compiler,
                )
            {
                drift_expectations.push(format!(
                    "<pCCUsed> {}",
                    format_keil_version_code(expected_pcc_code, request.target.compiler)
                ));
            }

            // 2. Check selected local compiler / T2 Profile version & folder drift
            let explicit_selected_exe = match request.target.compiler {
                KeilCompilerKind::Ac5 => request.toolchains.armcc_executable.as_deref(),
                KeilCompilerKind::Ac6 => request.toolchains.armclang_executable.as_deref(),
            }
            .filter(|p| !p.as_os_str().is_empty());

            let mut selected_ver_code = request
                .toolchains
                .keil_version_code(request.target.compiler);
            if selected_ver_code.is_none()
                && let Some(sel_exe) = explicit_selected_exe
            {
                selected_ver_code = crate::lsp::probe_keil_compiler_version_code_cached(
                    sel_exe,
                    request.target.compiler,
                )
                .await;
            }

            if let (Some(sel_code), Some(obs_code)) = (selected_ver_code, banner.version_code)
                && !keil_version_codes_compatible(sel_code, obs_code, request.target.compiler)
            {
                let label = format_keil_version_code(sel_code, request.target.compiler);
                if !drift_expectations.iter().any(|e| e.contains(&label)) {
                    drift_expectations.push(label);
                }
            }

            if let (Some(sel_exe), Some(obs_folder)) =
                (explicit_selected_exe, banner.folder.as_deref())
                && let Some(sel_bin) = sel_exe.parent()
                && FilePathKey::from_path(&strip_windows_verbatim_prefix(sel_bin))
                    != FilePathKey::from_path(obs_folder)
            {
                drift_expectations
                    .push(strip_windows_verbatim_prefix(sel_bin).display().to_string());
            }
        }

        if !drift_expectations.is_empty() {
            emit_sys_log(
                BuildStage::Build,
                pinara_core::tr!(
                    "engine.providers.keil_compiler_drift_warn",
                    observed = &observed_line,
                    expected = drift_expectations.join(" / ")
                ),
            );
        }
    }

    // Red Line #2: If exit code >= 2 or terminated, NEVER capture or touch residual `.axf` on disk!
    let Some(verdict) = verdict_opt else {
        let headline = pinara_core::tr!(
            "core.build.classify_terminated",
            stage = BuildStage::Build.label()
        );
        return make_keil_failure(
            request,
            identity,
            output_dir_abs,
            BuildFailureKind::CompileFailed,
            headline,
            started_wall_ms,
            started_mono,
            cmd_display,
            exit_code_opt,
            Some(proc_res),
            diagnostics,
            total_dropped_chunks,
        );
    };

    if !verdict.is_success() {
        let first_diag_msg = diagnostics
            .items
            .iter()
            .find(|d| d.severity == pinara_core::DiagnosticSeverity::Error)
            .map(|d| d.message.clone())
            .or_else(|| {
                decoded_log
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .map(|l| l.trim().to_string())
            })
            .unwrap_or_default();
        let has_link_err = diagnostics.items.iter().any(|d| {
            d.phase == pinara_core::DiagnosticPhase::Link
                && d.severity == pinara_core::DiagnosticSeverity::Error
        });

        let (kind, headline) = match verdict {
            Uv4ExitVerdict::Errors => (
                if has_link_err {
                    BuildFailureKind::LinkFailed
                } else {
                    BuildFailureKind::CompileFailed
                },
                pinara_core::tr!("engine.providers.uv4_exit_errors", detail = first_diag_msg),
            ),
            Uv4ExitVerdict::FatalErrors => (
                BuildFailureKind::CompileFailed,
                pinara_core::tr!("engine.providers.uv4_exit_fatal", detail = first_diag_msg),
            ),
            Uv4ExitVerdict::CannotOpenProject => (
                BuildFailureKind::ConfigureFailed,
                pinara_core::tr!(
                    "engine.providers.uv4_exit_cannot_open_project",
                    path = uvprojx_abs.display()
                ),
            ),
            Uv4ExitVerdict::DeviceNotFound => (
                BuildFailureKind::ConfigureFailed,
                pinara_core::tr!(
                    "engine.providers.uv4_exit_device_not_found",
                    device = &request.target.device
                ),
            ),
            Uv4ExitVerdict::ErrorWritingProject => (
                BuildFailureKind::ConfigureFailed,
                pinara_core::tr!("engine.providers.uv4_exit_write_error").to_string(),
            ),
            Uv4ExitVerdict::XmlReadError => (
                BuildFailureKind::ConfigureFailed,
                pinara_core::tr!("engine.providers.uv4_exit_xml_error").to_string(),
            ),
            Uv4ExitVerdict::ToolchainOrLicenseError => (
                BuildFailureKind::ConfigureFailed,
                pinara_core::tr!("engine.providers.uv4_exit_toolchain_or_license").to_string(),
            ),
            Uv4ExitVerdict::UnknownFailure(code) => (
                BuildFailureKind::CompileFailed,
                pinara_core::tr!(
                    "engine.providers.uv4_exit_unknown",
                    code = code,
                    detail = first_diag_msg
                ),
            ),
            Uv4ExitVerdict::Succeeded | Uv4ExitVerdict::SucceededWithWarnings => unreachable!(),
        };

        emit_sys_log(BuildStage::Build, headline.clone());
        return make_keil_failure(
            request,
            identity,
            output_dir_abs,
            kind,
            headline,
            started_wall_ms,
            started_mono,
            cmd_display,
            exit_code_opt,
            Some(proc_res),
            diagnostics,
            total_dropped_chunks,
        );
    }

    if verdict == Uv4ExitVerdict::SucceededWithWarnings {
        emit_sys_log(
            BuildStage::Build,
            pinara_core::tr!("engine.providers.uv4_exit_succeeded_warnings").to_string(),
        );
    }

    // Verify & snapshot output artifact (only reached on exit code 0 or 1!)
    finalize_keil_artifact_and_summary(
        request,
        identity,
        output_dir_abs,
        expected_artifact_abs,
        pre_build_mtime,
        pre_build_flash_img,
        verdict == Uv4ExitVerdict::SucceededWithWarnings,
        exit_code_opt,
        started_wall_ms,
        started_mono,
        cmd_display,
        proc_res,
        diagnostics,
        cancel,
        &mut total_dropped_chunks,
        event_tx,
        &log_tx,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn finalize_keil_artifact_and_summary(
    request: &KeilBuildRequest,
    identity: BuildTargetIdentity,
    output_dir_abs: PathBuf,
    expected_artifact_abs: PathBuf,
    pre_build_mtime: Option<SystemTime>,
    pre_build_flash_img: Result<Option<crate::cmake::build::PreBuildFlashImageCheck>, PinaraError>,
    has_warnings_status: bool,
    exit_code: Option<i32>,
    started_wall_ms: u64,
    started_mono: Instant,
    cmd_display: String,
    proc_res: ProcessResult,
    diagnostics: DiagnosticCollection,
    cancel: CancelToken,
    total_dropped_chunks: &mut u64,
    event_tx: &mpsc::UnboundedSender<BuildEvent>,
    log_tx: &mpsc::Sender<BuildLogBatch>,
) -> BuildRunOutcome {
    let _ = event_tx.send(BuildEvent::PhaseChanged(BuildStage::VerifyOutput));
    let emit_sys_log = |stage: BuildStage, text: String| {
        let _ = log_tx.try_send(BuildLogBatch {
            chunks: vec![BuildLogChunk {
                stage,
                stream: BuildLogStream::System,
                text_lossy: text,
                timestamp_ms: current_unix_ms(),
            }],
            dropped_chunks: 0,
        });
    };

    let build_status = if has_warnings_status || diagnostics.warning_count() > 0 {
        BuildStatus::SucceededWithWarnings
    } else {
        BuildStatus::Succeeded
    };

    if request.target.output_kind == KeilOutputKind::StaticLibrary {
        let lib_meta = tokio::fs::metadata(&expected_artifact_abs).await;
        match lib_meta {
            Ok(meta) if meta.is_file() && meta.len() > 0 => {
                emit_sys_log(
                    BuildStage::VerifyOutput,
                    pinara_core::tr!(
                        "engine.providers.keil_static_lib_verified",
                        path = expected_artifact_abs.display(),
                        bytes = meta.len()
                    ),
                );
            }
            _ => {
                let err_msg = pinara_core::tr!(
                    "engine.providers.elf_missing_after_build",
                    path = expected_artifact_abs.display()
                );
                emit_sys_log(BuildStage::VerifyOutput, err_msg.clone());
                return make_keil_failure(
                    request,
                    identity,
                    output_dir_abs,
                    BuildFailureKind::ArtifactVerificationFailed,
                    err_msg,
                    started_wall_ms,
                    started_mono,
                    cmd_display,
                    exit_code,
                    Some(proc_res),
                    diagnostics,
                    *total_dropped_chunks,
                );
            }
        }

        let _ = event_tx.send(BuildEvent::PhaseChanged(BuildStage::Completed));
        let finished_wall_ms = current_unix_ms();
        let summary = BuildRunSummary {
            task_id: request.task_id,
            workspace_id: request.workspace_id,
            workspace_epoch: request.workspace_epoch,
            action: request.action,
            target_identity: Some(identity),
            preset_name: request.target.compiler.badge_label().to_string(),
            target_name: Some(request.target.target_name.clone()),
            build_dir: output_dir_abs,
            parallel_jobs: request.parallel_jobs,
            configured_this_run: false,
            status: build_status,
            started_at_ms: started_wall_ms,
            finished_at_ms: finished_wall_ms,
            duration_ms: started_mono.elapsed().as_millis() as u64,
            command_line_display: cmd_display,
            exit_code,
            verified_elf: None,
            artifact: None,
            source_modified_during_build: false,
            stdout_truncated: proc_res.stdout_truncated,
            stderr_truncated: proc_res.stderr_truncated,
            job_cleanup_error: proc_res.job_cleanup_error.clone(),
        };
        return BuildRunOutcome {
            summary,
            linker_overflows: Vec::new(),
            file_api: None,
            toolchain_verification: None,
            configure_result: None,
            build_result: Some(proc_res),
            diagnostics,
            dropped_log_chunks: *total_dropped_chunks,
        };
    }

    // Executable `.axf`: verify ELF32 EM_ARM magic & capture snapshot
    let path_for_verify = expected_artifact_abs.clone();
    let mut dir = request.workspace_root.join(&request.project.project_file);
    dir.pop();
    let files = request.target.resolved_files(&request.project.rte_files);
    let scatter = request.target.scatter_file_from_uvprojx.clone();
    let verified_res = tokio::task::spawn_blocking(move || {
        let elf = verify_arm_elf32_sync(&path_for_verify, pre_build_mtime)?;
        // UV4 can skip a same-second edit and still return success.
        if let (Some(false), Some(previous)) = (elf.mtime_changed, pre_build_mtime) {
            use pinara_core::KeilFileType::{AsmSource, CSource, CppSource, Library, Object};
            let inputs = files
                .into_iter()
                .filter(|f| {
                    f.included_in_build
                        && matches!(
                            f.file_type,
                            CSource | CppSource | AsmSource | Object | Library
                        )
                })
                .map(|f| f.path_from_uvprojx_dir)
                .chain(scatter);
            for input in inputs {
                let path = dir.join(input);
                if std::fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .is_ok_and(|mtime| mtime > previous)
                {
                    return Err(pinara_core::tr!(
                        "engine.providers.uv4_unchanged_output",
                        path = path.display()
                    )
                    .to_string());
                }
            }
        }
        Ok(elf)
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r);

    let verified_elf = match verified_res {
        Ok(elf) => {
            let mtime_note = match elf.mtime_changed {
                Some(false) => pinara_core::tr!("engine.cmake.elf_mtime_unchanged"),
                Some(true) => pinara_core::tr!("engine.cmake.elf_mtime_updated"),
                None => "",
            };
            emit_sys_log(
                BuildStage::VerifyOutput,
                pinara_core::tr!(
                    "engine.cmake.log_elf_verified",
                    path = elf.path.display(),
                    bytes = elf.byte_len,
                    bits = if elf.is_64bit { 64 } else { 32 },
                    endian = if elf.little_endian { "LE" } else { "BE" },
                    machine = &elf.machine_name,
                    note = mtime_note
                ),
            );
            elf
        }
        Err(err_msg) => {
            emit_sys_log(BuildStage::VerifyOutput, err_msg.clone());
            return make_keil_failure(
                request,
                identity,
                output_dir_abs,
                BuildFailureKind::ArtifactVerificationFailed,
                err_msg,
                started_wall_ms,
                started_mono,
                cmd_display,
                exit_code,
                Some(proc_res),
                diagnostics,
                *total_dropped_chunks,
            );
        }
    };

    let finished_wall_ms = current_unix_ms();
    let mut artifact = None;
    if let Some(store) = request.artifact_store.clone() {
        let diag_summary: DiagnosticsSummary = diagnostics.to_summary();
        let locked_profile_tag = match request.target.compiler {
            KeilCompilerKind::Ac6 => request
                .toolchains
                .selected_ac6_profile_id
                .as_deref()
                .unwrap_or(""),
            KeilCompilerKind::Ac5 => request
                .toolchains
                .selected_ac5_profile_id
                .as_deref()
                .unwrap_or(""),
        };
        let tc_fp = sha256_hex(
            format!(
                "keil|{}|{}|{}|{}",
                request.target.compiler.badge_label(),
                request.target.compiler_used_tag.as_deref().unwrap_or(""),
                locked_profile_tag,
                request.target.device
            )
            .as_bytes(),
        );
        let cfg_digest = sha256_hex(identity.display_summary().as_bytes());
        let mut input = ArtifactCaptureInput {
            artifact_id: format!("art-{finished_wall_ms}-{}", request.task_id.0),
            workspace_root: strip_windows_verbatim_prefix(&request.workspace_root),
            target_identity: Some(identity.clone()),
            target_id: Some(request.target.target_name.clone()),
            target_name: Some(request.target.target_name.clone()),
            configure_preset: format!("Keil ({})", request.target.compiler.badge_label()),
            toolchain_fingerprint: tc_fp,
            configuration_digest: cfg_digest,
            build_directory: output_dir_abs.clone(),
            original_elf_path: verified_elf.path.clone(),
            build_started_at_ms: started_wall_ms,
            build_finished_at_ms: finished_wall_ms,
            source_state: SourceStateSummary {
                configured_this_run: false,
                modified_during_build: false,
            },
            diagnostics: diag_summary,
            build_configuration: Some(request.target.target_name.clone()),
            memory_layout: request.memory_layout.clone(),
            raw_build_output: Some(format!(
                "{}\n{}",
                proc_res.stdout_lossy(),
                proc_res.stderr_lossy()
            )),
            flash_image: None,
        };
        let deadline = started_mono.checked_add(request.build_timeout);
        let captured = tokio::task::spawn_blocking(move || {
            input.flash_image = crate::cmake::build::resolve_post_build_flash_image(
                pre_build_flash_img?,
                verified_elf.mtime_changed == Some(true),
                &cancel,
                deadline,
            )?;
            store.capture_with_budget_sync(input, &cancel, deadline)
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| e.to_string()));
        match captured {
            Ok(a) => {
                let warning = if a.supports_full_source_debug() {
                    ""
                } else if a.debug_info.split_debug_reference {
                    pinara_core::tr!("engine.cmake.snapshot_warn_split_dwarf")
                } else {
                    pinara_core::tr!("engine.cmake.snapshot_warn_no_dwarf")
                };
                emit_sys_log(
                    BuildStage::VerifyOutput,
                    pinara_core::tr!(
                        "engine.cmake.log_snapshot_created",
                        sha256 = &a.elf_sha256,
                        path = a.snapshot_elf_path.display(),
                        warning = warning
                    ),
                );
                artifact = Some(a);
            }
            Err(err) => {
                let err_msg = pinara_core::tr!("engine.cmake.snapshot_failed", err = err);
                emit_sys_log(BuildStage::VerifyOutput, err_msg.clone());
                return make_keil_failure(
                    request,
                    identity,
                    output_dir_abs,
                    BuildFailureKind::ArtifactSnapshotFailed,
                    err_msg,
                    started_wall_ms,
                    started_mono,
                    cmd_display,
                    exit_code,
                    Some(proc_res),
                    diagnostics,
                    *total_dropped_chunks,
                );
            }
        }
    }

    let _ = event_tx.send(BuildEvent::PhaseChanged(BuildStage::Completed));
    let duration_ms = started_mono.elapsed().as_millis() as u64;
    let summary = BuildRunSummary {
        task_id: request.task_id,
        workspace_id: request.workspace_id,
        workspace_epoch: request.workspace_epoch,
        action: request.action,
        target_identity: Some(identity),
        preset_name: format!("Keil ({})", request.target.compiler.badge_label()),
        target_name: Some(request.target.target_name.clone()),
        build_dir: output_dir_abs,
        parallel_jobs: request.parallel_jobs,
        configured_this_run: false,
        status: build_status,
        started_at_ms: started_wall_ms,
        finished_at_ms: finished_wall_ms,
        duration_ms,
        command_line_display: cmd_display,
        exit_code,
        verified_elf: Some(verified_elf),
        artifact,
        source_modified_during_build: false,
        stdout_truncated: proc_res.stdout_truncated,
        stderr_truncated: proc_res.stderr_truncated,
        job_cleanup_error: proc_res.job_cleanup_error.clone(),
    };

    BuildRunOutcome {
        summary,
        linker_overflows: Vec::new(),
        file_api: None,
        toolchain_verification: None,
        configure_result: None,
        build_result: Some(proc_res),
        diagnostics,
        dropped_log_chunks: *total_dropped_chunks,
    }
}

/// Verifies an ARM ELF32 (`.axf` / `.elf`) output file exists, is non-empty, and has valid ELF32 `EM_ARM` magic.
pub(crate) fn verify_arm_elf32_sync(
    path: &Path,
    pre_build_mtime: Option<SystemTime>,
) -> Result<ElfFormatSummary, String> {
    let meta = std::fs::metadata(path).map_err(|_| {
        pinara_core::tr!(
            "engine.providers.elf_missing_after_build",
            path = path.display()
        )
    })?;
    if !meta.is_file() || meta.len() < 20 {
        return Err(pinara_core::tr!(
            "engine.providers.elf_invalid_header",
            path = path.display(),
            reason = "file too small"
        ));
    }
    let mut header_buf = [0u8; 64];
    let mut file = std::fs::File::open(path).map_err(|e| {
        pinara_core::tr!(
            "engine.providers.elf_invalid_header",
            path = path.display(),
            reason = e
        )
    })?;
    let n = file.read(&mut header_buf).map_err(|e| {
        pinara_core::tr!(
            "engine.providers.elf_invalid_header",
            path = path.display(),
            reason = e
        )
    })?;
    let Some(hdr) = parse_elf_header_bytes(&header_buf[..n]) else {
        return Err(pinara_core::tr!(
            "engine.providers.elf_invalid_header",
            path = path.display(),
            reason = "missing 0x7fELF magic"
        ));
    };
    if hdr.is_64bit || hdr.machine != 40 {
        return Err(pinara_core::tr!(
            "engine.providers.elf_invalid_header",
            path = path.display(),
            reason = format!(
                "expected 32-bit EM_ARM (40), got {}-bit {} ({})",
                if hdr.is_64bit { 64 } else { 32 },
                hdr.machine_name,
                hdr.machine
            )
        ));
    }
    let post_mtime = meta.modified().ok();
    let mtime_changed = match (pre_build_mtime, post_mtime) {
        (Some(before), Some(after)) => Some(after > before),
        (None, Some(_)) => Some(true),
        _ => None,
    };

    Ok(ElfFormatSummary {
        path: strip_windows_verbatim_prefix(path),
        byte_len: meta.len(),
        is_64bit: hdr.is_64bit,
        little_endian: hdr.little_endian,
        machine: hdr.machine,
        machine_name: hdr.machine_name,
        mtime_changed,
    })
}

/// Parses Keil or Makefile build output on a background blocking thread with mixed UTF-8 / Windows ACP
/// GBK decoding and multi-root path resolution (`project_dir` -> `build_dir` -> `workspace_root`).
pub(crate) async fn extract_keil_or_make_diagnostics(
    workspace_root: PathBuf,
    project_dir: PathBuf,
    build_dir: PathBuf,
    stdout_bytes: &[u8],
    stderr_bytes: &[u8],
    build_failed: bool,
    hint: DiagnosticToolchainHint,
) -> DiagnosticCollection {
    let out_vec = stdout_bytes.to_vec();
    let err_vec = stderr_bytes.to_vec();
    let clean_ws = strip_windows_verbatim_prefix(&workspace_root);
    let clean_proj = strip_windows_verbatim_prefix(&project_dir);
    let clean_bld = strip_windows_verbatim_prefix(&build_dir);

    tokio::task::spawn_blocking(move || {
        let out_dual = crate::platform::decode_process_output_dual(&out_vec);
        let err_dual = crate::platform::decode_process_output_dual(&err_vec);

        let mut col = parse_build_diagnostics_with_hint(
            "",
            "",
            false,
            &out_dual.mixed,
            &err_dual.mixed,
            build_failed,
            hint,
        );
        col.resolve_paths_with_project_dir(&clean_ws, &clean_proj, &clean_bld, |p| p.is_file());

        let has_missing = col.items.iter().any(|d| {
            (d.raw_path.is_some() && !d.path_exists)
                || d.include_stack.iter().any(|r| !r.path_exists)
                || d.related.iter().any(|r| !r.path_exists)
        });
        let has_non_ascii =
            out_vec.iter().any(|&b| b >= 0x80) || err_vec.iter().any(|&b| b >= 0x80);
        if has_missing && has_non_ascii {
            let mut ansi_col = parse_build_diagnostics_with_hint(
                "",
                "",
                false,
                &out_dual.ansi,
                &err_dual.ansi,
                build_failed,
                hint,
            );
            ansi_col.resolve_paths_with_project_dir(&clean_ws, &clean_proj, &clean_bld, |p| {
                p.is_file()
            });
            let mut all_pairs =
                Vec::with_capacity(out_dual.line_pairs.len() + err_dual.line_pairs.len());
            all_pairs.extend(out_dual.line_pairs);
            all_pairs.extend(err_dual.line_pairs);
            crate::platform::recover_diagnostics_from_ansi_line_candidates(
                &mut col, &ansi_col, &all_pairs,
            );
        }
        col
    })
    .await
    .unwrap_or_default()
}

async fn stream_uv4_log_file(
    log_path: PathBuf,
    interval: Duration,
    mut stop_rx: oneshot::Receiver<()>,
    log_tx: mpsc::Sender<BuildLogBatch>,
) -> (Vec<u8>, u64) {
    let mut offset: u64 = 0;
    let mut dropped_chunks: u64 = 0;
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticker.tick().await;

    loop {
        tokio::select! {
            _ = &mut stop_rx => {
                break;
            }
            _ = ticker.tick() => {
                drain_new_log_lines(&log_path, &mut offset, false, &log_tx, &mut dropped_chunks);
            }
        }
    }

    loop {
        let previous = offset;
        drain_new_log_lines(&log_path, &mut offset, true, &log_tx, &mut dropped_chunks);
        if offset == previous {
            break;
        }
        tokio::task::yield_now().await;
    }
    let all_bytes = std::fs::read(&log_path).unwrap_or_default();
    (all_bytes, dropped_chunks)
}

fn drain_new_log_lines(
    log_path: &Path,
    offset: &mut u64,
    final_flush: bool,
    log_tx: &mpsc::Sender<BuildLogBatch>,
    dropped_chunks: &mut u64,
) {
    let Ok(mut file) = std::fs::File::open(log_path) else {
        return;
    };
    let Ok(meta) = file.metadata() else {
        return;
    };
    if meta.len() <= *offset {
        return;
    }
    if file.seek(SeekFrom::Start(*offset)).is_err() {
        return;
    }
    let to_read = (meta.len() - *offset).min(256 * 1024) as usize;
    let mut buf = vec![0u8; to_read];
    let Ok(n) = file.read(&mut buf) else {
        return;
    };
    if n == 0 {
        return;
    }
    buf.truncate(n);

    let consume_len =
        crate::process::output_segment_len(&buf, final_flush && *offset + n as u64 >= meta.len());
    if consume_len == 0 {
        return;
    }

    *offset += consume_len as u64;
    let decoded = crate::platform::decode_process_output_mixed(&buf[..consume_len]);
    if decoded.is_empty() {
        return;
    }

    let mut chunks = Vec::with_capacity(DEFAULT_LOG_BATCH_MAX_CHUNKS);
    chunks.push(BuildLogChunk {
        stage: BuildStage::Build,
        stream: BuildLogStream::Stdout,
        text_lossy: decoded,
        timestamp_ms: current_unix_ms(),
    });
    if log_tx
        .try_send(BuildLogBatch {
            chunks,
            dropped_chunks: *dropped_chunks,
        })
        .is_err()
    {
        *dropped_chunks = dropped_chunks.saturating_add(1);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn make_keil_failure(
    request: &KeilBuildRequest,
    identity: BuildTargetIdentity,
    build_dir: PathBuf,
    kind: BuildFailureKind,
    headline: String,
    started_wall_ms: u64,
    started_mono: Instant,
    command_line_display: String,
    exit_code: Option<i32>,
    build_result: Option<ProcessResult>,
    diagnostics: DiagnosticCollection,
    dropped_log_chunks: u64,
) -> BuildRunOutcome {
    let summary = BuildRunSummary {
        task_id: request.task_id,
        workspace_id: request.workspace_id,
        workspace_epoch: request.workspace_epoch,
        action: request.action,
        target_identity: Some(identity),
        preset_name: format!("Keil ({})", request.target.compiler.badge_label()),
        target_name: Some(request.target.target_name.clone()),
        build_dir,
        parallel_jobs: request.parallel_jobs,
        configured_this_run: false,
        status: BuildStatus::Failed { kind, headline },
        started_at_ms: started_wall_ms,
        finished_at_ms: current_unix_ms(),
        duration_ms: started_mono.elapsed().as_millis() as u64,
        command_line_display,
        exit_code,
        verified_elf: None,
        artifact: None,
        source_modified_during_build: false,
        stdout_truncated: build_result.as_ref().is_some_and(|r| r.stdout_truncated),
        stderr_truncated: build_result.as_ref().is_some_and(|r| r.stderr_truncated),
        job_cleanup_error: build_result
            .as_ref()
            .and_then(|r| r.job_cleanup_error.clone()),
    };
    BuildRunOutcome {
        summary,
        linker_overflows: build_result
            .as_ref()
            .map(|r| {
                let output = format!("{}\n{}", r.stdout_lossy(), r.stderr_lossy());
                pinara_core::extract_linker_overflows(&diagnostics, &output)
            })
            .unwrap_or_default(),
        file_api: None,
        toolchain_verification: None,
        configure_result: None,
        build_result,
        diagnostics,
        dropped_log_chunks,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn make_keil_interrupted(
    request: &KeilBuildRequest,
    identity: BuildTargetIdentity,
    build_dir: PathBuf,
    status: BuildStatus,
    started_wall_ms: u64,
    started_mono: Instant,
    command_line_display: String,
    build_result: Option<ProcessResult>,
    dropped_log_chunks: u64,
) -> BuildRunOutcome {
    let summary = BuildRunSummary {
        task_id: request.task_id,
        workspace_id: request.workspace_id,
        workspace_epoch: request.workspace_epoch,
        action: request.action,
        target_identity: Some(identity),
        preset_name: format!("Keil ({})", request.target.compiler.badge_label()),
        target_name: Some(request.target.target_name.clone()),
        build_dir,
        parallel_jobs: request.parallel_jobs,
        configured_this_run: false,
        status,
        started_at_ms: started_wall_ms,
        finished_at_ms: current_unix_ms(),
        duration_ms: started_mono.elapsed().as_millis() as u64,
        command_line_display,
        exit_code: None,
        verified_elf: None,
        artifact: None,
        source_modified_during_build: false,
        stdout_truncated: build_result.as_ref().is_some_and(|r| r.stdout_truncated),
        stderr_truncated: build_result.as_ref().is_some_and(|r| r.stderr_truncated),
        job_cleanup_error: build_result
            .as_ref()
            .and_then(|r| r.job_cleanup_error.clone()),
    };
    BuildRunOutcome {
        summary,
        linker_overflows: Vec::new(),
        file_api: None,
        toolchain_verification: None,
        configure_result: None,
        build_result,
        diagnostics: DiagnosticCollection::default(),
        dropped_log_chunks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_outcomes_preserve_log_and_cleanup_fields() {
        use pinara_core::{
            BuildActionKind, KeilBuildBackendMode, TaskId, WorkspaceEpoch, WorkspaceId,
            WorkspaceTrustState,
        };
        let project = pinara_core::parse_uvprojx_str(
            r#"<Project><Targets><Target><TargetName>demo</TargetName><ToolsetName>ARM-ADS</ToolsetName><TargetOption><TargetCommonOption><OutputName>demo</OutputName><CreateExecutable>1</CreateExecutable></TargetCommonOption></TargetOption></Target></Targets></Project>"#,
            "demo.uvprojx",
        ).unwrap();
        let request = KeilBuildRequest {
            task_id: TaskId(1),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            trust_state: WorkspaceTrustState::Trusted,
            action: BuildActionKind::Build,
            backend_mode: KeilBuildBackendMode::Uv4,
            workspace_root: ".".into(),
            target: project.targets[0].clone(),
            project,
            toolchains: Default::default(),
            parallel_jobs: 2,
            build_timeout: Duration::from_secs(1),
            log_batch_interval: Duration::from_millis(50),
            artifact_store: None,
            memory_layout: Default::default(),
            flash_config: None,
        };
        crate::cmake::build::assert_interrupted_outcomes(|status, result| {
            make_keil_interrupted(
                &request,
                BuildTargetIdentity::for_keil("demo.uvprojx", "demo"),
                "build".into(),
                status,
                0,
                Instant::now(),
                "tool".into(),
                Some(result),
                2,
            )
        });
    }

    #[tokio::test]
    async fn uv4_final_burst_drains_to_end_including_long_line() {
        let path = std::env::temp_dir().join(format!(
            "pinara-uv4-tail-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let mut bytes = vec![b'x'; 400 * 1024];
        bytes[256 * 1024 - 1..256 * 1024 + 2].copy_from_slice("中".as_bytes());
        bytes.extend_from_slice("中文 FINAL MARKER".as_bytes());
        std::fs::write(&path, &bytes).unwrap();
        let (tx, mut rx) = mpsc::channel(16);
        let (stop_tx, stop_rx) = oneshot::channel();
        stop_tx.send(()).unwrap();
        let (stored, dropped) =
            stream_uv4_log_file(path.clone(), Duration::from_millis(50), stop_rx, tx).await;
        let mut live = String::new();
        while let Some(batch) = rx.recv().await {
            for chunk in batch.chunks {
                live.push_str(&chunk.text_lossy);
            }
        }
        assert_eq!(stored, bytes);
        assert_eq!(live, String::from_utf8(bytes).unwrap());
        assert_eq!(dropped, 0);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn maps_all_uv4_exit_codes_treating_one_as_warning_success() {
        assert_eq!(map_uv4_exit_code(0), Uv4ExitVerdict::Succeeded);
        assert!(map_uv4_exit_code(0).is_success());
        assert_eq!(map_uv4_exit_code(1), Uv4ExitVerdict::SucceededWithWarnings);
        assert!(map_uv4_exit_code(1).is_success());
        assert!(!map_uv4_exit_code(2).is_success());
        assert!(!map_uv4_exit_code(3).is_success());
        assert_eq!(map_uv4_exit_code(11), Uv4ExitVerdict::CannotOpenProject);
        assert_eq!(map_uv4_exit_code(12), Uv4ExitVerdict::DeviceNotFound);
        assert_eq!(
            map_uv4_exit_code(20),
            Uv4ExitVerdict::ToolchainOrLicenseError
        );
    }
}
