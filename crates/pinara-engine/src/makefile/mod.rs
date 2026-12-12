use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use pinara_core::{
    BuildActionKind, BuildFailureKind, BuildLogStream, BuildRunSummary, BuildStage, BuildStatus,
    BuildTargetIdentity, DiagnosticCollection, DiagnosticPhase, DiagnosticSeverity,
    DiagnosticToolchainHint, DiagnosticsSummary, ElfFormatSummary, MakefileEvalOptions,
    MakefileProject, PinaraError, ProcessExitStatus, ProcessRequest, ProcessResult,
    ProviderToolchainPaths, SourceStateSummary, TaskId, WorkspaceEpoch, WorkspaceId,
    WorkspaceTrustState, parse_elf_header_bytes, parse_makefile_bytes_with_options, sha256_hex,
    strip_windows_verbatim_prefix,
};
use tokio::io::AsyncReadExt as _;
use tokio::sync::mpsc;

use crate::cmake::build::run_process_with_batched_logs;
use crate::cmake::{
    BuildDirLockRegistry, BuildEvent, BuildLogBatch, BuildLogChunk, BuildRunOutcome,
};
use crate::keil::uv4_runner::extract_keil_or_make_diagnostics;
use crate::persistence::{ArtifactCaptureInput, ArtifactStore, current_unix_ms};
use crate::process::CancelToken;

/// Default wall-clock timeout for a GNU Make embedded firmware build.
pub const DEFAULT_MAKEFILE_BUILD_TIMEOUT: Duration = Duration::from_secs(600);

/// Request parameters for a trusted CubeMX / embedded `Makefile` build (`B2-04`, §3.3.1).
#[derive(Debug, Clone)]
pub struct MakefileBuildRequest {
    pub task_id: TaskId,
    pub workspace_id: WorkspaceId,
    pub workspace_epoch: WorkspaceEpoch,
    pub trust_state: WorkspaceTrustState,
    pub action: BuildActionKind,
    pub workspace_root: PathBuf,
    pub project: MakefileProject,
    pub goal: String,
    pub toolchains: ProviderToolchainPaths,
    /// Optional explicit Make variable overrides (`KEY=VALUE`, e.g. `DEBUG=0`) shared with derived `clangd` evaluation.
    pub make_variables: BTreeMap<String, String>,
    pub parallel_jobs: usize,
    pub build_timeout: Duration,
    pub log_batch_interval: Duration,
    pub artifact_store: Option<ArtifactStore>,
    pub memory_layout: pinara_core::MemoryLayoutSpec,
    pub flash_config: Option<pinara_core::ProjectFlashConfig>,
}

/// Constructs the deterministic `MakefileEvalOptions` shared between GNU Make execution and
/// derived `compile_commands.json` generation so `GCC_PATH` and conditional flags (`DEBUG`, `OS`, etc.) never diverge.
pub fn build_makefile_eval_options(
    toolchains: &ProviderToolchainPaths,
    make_variables: &BTreeMap<String, String>,
) -> MakefileEvalOptions {
    let mut opts = MakefileEvalOptions::default();
    if let Some(gcc) = toolchains
        .arm_gcc_executable
        .as_ref()
        .filter(|p| !p.as_os_str().is_empty())
    {
        let looks_like_prefixed_gcc = gcc
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.to_ascii_lowercase().ends_with("gcc"));
        if looks_like_prefixed_gcc && let Some(bin) = gcc.parent() {
            let norm = strip_windows_verbatim_prefix(bin)
                .to_string_lossy()
                .replace('\\', "/")
                .trim_end_matches('/')
                .to_string();
            opts.env_vars.insert("GCC_PATH".to_string(), norm);
        } else {
            opts.env_vars.insert("GCC_PATH".to_string(), String::new());
        }
    } else if let Some(host_gcc_path) = std::env::var_os("GCC_PATH") {
        opts.env_vars.insert(
            "GCC_PATH".to_string(),
            host_gcc_path.to_string_lossy().into_owned(),
        );
    }
    for (k, v) in make_variables {
        opts.command_line_vars.insert(k.clone(), v.clone());
    }
    opts
}

/// Builds a child `PATH` environment variable value prepending explicit `arm-none-eabi-gcc` and
/// GNU Make binary directories ahead of the host `PATH` so `Makefile` builds never rely on global `PATH` luck (§3.3.1 #1).
pub fn build_locked_makefile_path_env(toolchains: &ProviderToolchainPaths) -> Option<OsString> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(gcc) = toolchains.arm_gcc_executable.as_ref()
        && let Some(bin) = gcc.parent()
        && bin.is_dir()
    {
        dirs.push(strip_windows_verbatim_prefix(bin));
    }
    if let Some(make) = toolchains.gnu_make_executable.as_ref()
        && let Some(bin) = make.parent()
        && bin.is_dir()
        && !dirs
            .iter()
            .any(|d| d == &strip_windows_verbatim_prefix(bin))
    {
        dirs.push(strip_windows_verbatim_prefix(bin));
    }
    if dirs.is_empty() {
        return None;
    }
    if let Some(existing) = std::env::var_os("PATH") {
        for p in std::env::split_paths(&existing) {
            if !p.as_os_str().is_empty() {
                dirs.push(p);
            }
        }
    }
    std::env::join_paths(dirs).ok()
}

/// Executes a trusted embedded `Makefile` build via `ProcessRunner` (Windows Job Object tree cleanup,
/// cancel/timeout, deterministic toolchain `PATH` injection, GCC/ld/Make diagnostics, and `.elf` snapshot capture).
pub async fn run_makefile_build_pipeline(
    request: MakefileBuildRequest,
    lock_registry: BuildDirLockRegistry,
    cancel: CancelToken,
    event_tx: mpsc::UnboundedSender<BuildEvent>,
    log_tx: mpsc::Sender<BuildLogBatch>,
) -> BuildRunOutcome {
    let outcome =
        run_makefile_build_pipeline_inner(&request, lock_registry, cancel, &event_tx, log_tx).await;
    let _ = event_tx.send(BuildEvent::Finished(Box::new(outcome.clone())));
    outcome
}

async fn run_makefile_build_pipeline_inner(
    request: &MakefileBuildRequest,
    lock_registry: BuildDirLockRegistry,
    cancel: CancelToken,
    event_tx: &mpsc::UnboundedSender<BuildEvent>,
    log_tx: mpsc::Sender<BuildLogBatch>,
) -> BuildRunOutcome {
    let started_wall_ms = current_unix_ms();
    let started_mono = Instant::now();
    let clean_ws = strip_windows_verbatim_prefix(&request.workspace_root);
    let makefile_abs = clean_ws.join(&request.project.project_file);
    let makefile_dir = makefile_abs
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| clean_ws.clone());
    let build_dir_abs = request.project.resolve_build_dir_abs(&makefile_dir);
    let effective_goal = if request.goal.trim().is_empty() {
        request.project.default_goal().to_string()
    } else {
        request.goal.trim().to_string()
    };
    let identity =
        BuildTargetIdentity::for_makefile(&request.project.project_file, &effective_goal);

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
        return make_make_failure(
            request,
            identity,
            effective_goal,
            build_dir_abs,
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

    let Some(make_exe) = request
        .toolchains
        .gnu_make_executable
        .as_ref()
        .filter(|p| p.is_file())
        .cloned()
    else {
        let headline = pinara_core::tr!("engine.providers.make_missing_executable").to_string();
        emit_sys_log(BuildStage::Preflight, headline.clone());
        return make_make_failure(
            request,
            identity,
            effective_goal,
            build_dir_abs,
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

    if !makefile_abs.is_file() {
        let headline = pinara_core::tr!(
            "engine.providers.make_missing_makefile",
            path = makefile_abs.display()
        );
        emit_sys_log(BuildStage::Preflight, headline.clone());
        return make_make_failure(
            request,
            identity,
            effective_goal,
            build_dir_abs,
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

    // Re-read on-disk Makefile right before execution with the exact bound toolchain & variable overrides.
    let eval_opts = build_makefile_eval_options(&request.toolchains, &request.make_variables);
    let (fresh_project, makefile_bytes) = match tokio::fs::read(&makefile_abs).await {
        Ok(bytes) => match parse_makefile_bytes_with_options(
            &bytes,
            request.project.project_file.clone(),
            &eval_opts,
        ) {
            Ok(parsed) => (parsed, bytes),
            Err(err) => {
                let headline = pinara_core::tr!(
                    "engine.providers.make_reparse_failed_before_build",
                    path = makefile_abs.display(),
                    err = err
                );
                emit_sys_log(BuildStage::Preflight, headline.clone());
                return make_make_failure(
                    request,
                    identity,
                    effective_goal,
                    build_dir_abs,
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
        },
        Err(err) => {
            let headline = pinara_core::tr!(
                "engine.providers.make_reparse_failed_before_build",
                path = makefile_abs.display(),
                err = err
            );
            emit_sys_log(BuildStage::Preflight, headline.clone());
            return make_make_failure(
                request,
                identity,
                effective_goal,
                build_dir_abs,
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

    let build_dir_abs = fresh_project.resolve_build_dir_abs(&makefile_dir);
    let effective_goal = if request.goal.trim().is_empty() {
        fresh_project.default_goal().to_string()
    } else {
        request.goal.trim().to_string()
    };
    let identity = BuildTargetIdentity::for_makefile(&fresh_project.project_file, &effective_goal);
    if !request.goal.trim().is_empty() && !fresh_project.goals.iter().any(|g| g == &effective_goal)
    {
        let headline = pinara_core::tr!(
            "engine.providers.make_goal_missing_on_disk",
            path = makefile_abs.display(),
            goal = &effective_goal
        );
        emit_sys_log(BuildStage::Preflight, headline.clone());
        return make_make_failure(
            request,
            identity,
            effective_goal,
            build_dir_abs,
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

    let _guard = match lock_registry.try_acquire(
        &build_dir_abs,
        request.task_id,
        format!("Makefile {} ({})", request.action.label(), effective_goal),
    ) {
        Ok(g) => g,
        Err(PinaraError::BuildDirBusy {
            active_task_id,
            active_operation,
            ..
        }) => {
            let headline = pinara_core::tr!(
                "engine.cmake.build_dir_busy",
                build_dir = build_dir_abs.display(),
                task_id = active_task_id,
                operation = active_operation
            );
            emit_sys_log(BuildStage::Preflight, headline.clone());
            return make_make_failure(
                request,
                identity,
                effective_goal,
                build_dir_abs,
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
            return make_make_failure(
                request,
                identity,
                effective_goal,
                build_dir_abs,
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

    if cancel.is_cancelled() {
        return make_make_cancelled(
            request,
            identity,
            effective_goal,
            build_dir_abs,
            BuildStage::Preflight,
            started_wall_ms,
            started_mono,
            String::new(),
            None,
            0,
        );
    }

    let mut env_overrides = BTreeMap::new();
    if let Some(locked_path) = build_locked_makefile_path_env(&request.toolchains) {
        env_overrides.insert(OsString::from("PATH"), locked_path);
    }
    let mut make_var_args: Vec<OsString> = Vec::new();
    if let Some(locked_gcc_dir) =
        fresh_project.locked_gcc_path_override(request.toolchains.arm_gcc_executable.as_deref())
    {
        env_overrides.insert(OsString::from("GCC_PATH"), OsString::from(&locked_gcc_dir));
        if fresh_project.gcc_path_from_makefile.is_some()
            && !request.make_variables.contains_key("GCC_PATH")
        {
            make_var_args.push(OsString::from(format!("GCC_PATH={locked_gcc_dir}")));
        }
    }
    for (k, v) in &request.make_variables {
        make_var_args.push(OsString::from(format!("{k}={v}")));
    }

    let bound_goal_elf = fresh_project.resolve_elf_for_goal_abs(&makefile_dir, &effective_goal);
    let inputs_path = build_dir_abs.join(".pinara-make-inputs.sha256");
    let build_inputs = sha256_hex(
        serde_json::json!({
            "makefile": makefile_abs,
            "contents_sha256": sha256_hex(&makefile_bytes),
            "goal": effective_goal,
            "make": make_exe,
            "compiler": fresh_project.resolve_effective_arm_gcc(
                &makefile_dir,
                request.toolchains.arm_gcc_executable.as_deref(),
                std::env::var_os("GCC_PATH").as_deref(),
            ),
            "compiler_version": request.toolchains.selected_gnu_version,
            "arguments": make_var_args,
            "environment": env_overrides.iter().collect::<Vec<_>>(),
            "evaluation_environment": eval_opts.env_vars,
        })
        .to_string()
        .as_bytes(),
    )
    .into_bytes();
    // Invalidate before any recipe can run, including clean and failed configuration switches.
    let previous_inputs = async {
        let previous = match tokio::fs::File::open(&inputs_path).await {
            Ok(file) => {
                let mut bytes = Vec::with_capacity(65);
                file.take(65).read_to_end(&mut bytes).await?;
                Some(bytes)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => return Err(err),
        };
        match tokio::fs::remove_file(&inputs_path).await {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        Ok(previous)
    }
    .await;
    let force_rebuild = match previous_inputs {
        Ok(previous) => {
            bound_goal_elf.is_some() && previous.as_deref() != Some(build_inputs.as_slice())
        }
        Err(source) => {
            return make_make_failure(
                request,
                identity,
                effective_goal,
                build_dir_abs,
                BuildFailureKind::ConfigureFailed,
                PinaraError::FileIo {
                    path: inputs_path,
                    source,
                }
                .to_string(),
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

    let makefile_name = makefile_abs
        .file_name()
        .map(|f| f.to_os_string())
        .unwrap_or_else(|| OsString::from("Makefile"));
    let mut total_dropped_chunks = 0u64;

    // Clean rebuild: NEVER recursively delete statically derived directory paths in Pinara!
    // Always delegate to the Makefile's own declared `clean` goal and require `clean` to succeed.
    if request.action.clean_first() {
        if !fresh_project.has_clean_goal {
            let headline = pinara_core::tr!("engine.providers.make_clean_missing_goal").to_string();
            emit_sys_log(BuildStage::Preflight, headline.clone());
            return make_make_failure(
                request,
                identity,
                effective_goal,
                build_dir_abs,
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

        emit_sys_log(
            BuildStage::Preflight,
            pinara_core::tr!(
                "engine.providers.make_clean_start",
                task_id = request.task_id.0,
                target = "make clean"
            ),
        );
        let mut clean_args = vec![
            OsString::from("-C"),
            makefile_dir.as_os_str().to_os_string(),
            OsString::from("-f"),
            makefile_name.clone(),
        ];
        clean_args.extend(make_var_args.iter().cloned());
        clean_args.push(OsString::from("clean"));
        let clean_cmd_display = format!(
            "\"{}\" -C \"{}\" -f \"{}\" clean",
            make_exe.display(),
            makefile_dir.display(),
            makefile_name.to_string_lossy()
        );
        let mut clean_req =
            ProcessRequest::new(request.task_id, make_exe.clone(), makefile_dir.clone())
                .args(clean_args)
                .timeout(Some(request.build_timeout));
        clean_req.workspace_id = request.workspace_id;
        clean_req.workspace_epoch = request.workspace_epoch;
        for (k, v) in &env_overrides {
            clean_req.environment_overrides.insert(k.clone(), v.clone());
        }
        let (clean_res, dropped) = run_process_with_batched_logs(
            clean_req,
            BuildStage::Preflight,
            request.log_batch_interval,
            cancel.clone(),
            log_tx.clone(),
        )
        .await;
        total_dropped_chunks = total_dropped_chunks.saturating_add(dropped);
        match clean_res.status {
            ProcessExitStatus::Cancelled => {
                return make_make_cancelled(
                    request,
                    identity,
                    effective_goal,
                    build_dir_abs,
                    BuildStage::Preflight,
                    started_wall_ms,
                    started_mono,
                    clean_cmd_display,
                    Some(clean_res),
                    total_dropped_chunks,
                );
            }
            ProcessExitStatus::TimedOut => {
                return make_make_timed_out(
                    request,
                    identity,
                    effective_goal,
                    build_dir_abs,
                    BuildStage::Preflight,
                    started_wall_ms,
                    started_mono,
                    clean_cmd_display,
                    Some(clean_res),
                    total_dropped_chunks,
                );
            }
            ProcessExitStatus::SpawnFailed(ref msg) => {
                let headline = pinara_core::tr!(
                    "core.build.classify_spawn_failed",
                    stage = BuildStage::Preflight.label(),
                    err = msg
                );
                emit_sys_log(BuildStage::Preflight, headline.clone());
                return make_make_failure(
                    request,
                    identity,
                    effective_goal,
                    build_dir_abs,
                    BuildFailureKind::SpawnFailed,
                    headline,
                    started_wall_ms,
                    started_mono,
                    clean_cmd_display,
                    None,
                    Some(clean_res),
                    DiagnosticCollection::default(),
                    total_dropped_chunks,
                );
            }
            ProcessExitStatus::Terminated => {
                let diagnostics = extract_keil_or_make_diagnostics(
                    clean_ws,
                    makefile_dir,
                    build_dir_abs.clone(),
                    &clean_res.stdout,
                    &clean_res.stderr,
                    true,
                    DiagnosticToolchainHint::Gnu,
                )
                .await;
                let headline = pinara_core::tr!(
                    "core.build.classify_terminated",
                    stage = BuildStage::Preflight.label()
                );
                emit_sys_log(BuildStage::Preflight, headline.clone());
                return make_make_failure(
                    request,
                    identity,
                    effective_goal,
                    build_dir_abs,
                    BuildFailureKind::ConfigureFailed,
                    headline,
                    started_wall_ms,
                    started_mono,
                    clean_cmd_display,
                    None,
                    Some(clean_res),
                    diagnostics,
                    total_dropped_chunks,
                );
            }
            ProcessExitStatus::Exited(code) if code != 0 => {
                let diagnostics = extract_keil_or_make_diagnostics(
                    clean_ws,
                    makefile_dir,
                    build_dir_abs.clone(),
                    &clean_res.stdout,
                    &clean_res.stderr,
                    true,
                    DiagnosticToolchainHint::Gnu,
                )
                .await;
                let detail =
                    first_make_error_detail(&diagnostics, &clean_res.stdout, &clean_res.stderr);
                let headline = pinara_core::tr!(
                    "engine.providers.make_clean_failed_headline",
                    code = code,
                    detail = detail
                );
                emit_sys_log(BuildStage::Preflight, headline.clone());
                return make_make_failure(
                    request,
                    identity,
                    effective_goal,
                    build_dir_abs,
                    BuildFailureKind::ConfigureFailed,
                    headline,
                    started_wall_ms,
                    started_mono,
                    clean_cmd_display,
                    Some(code),
                    Some(clean_res),
                    diagnostics,
                    total_dropped_chunks,
                );
            }
            ProcessExitStatus::Exited(_) => {}
        }
    }

    let require_elf_update = force_rebuild || request.action.clean_first();
    let pre_build_elf = if let Some(path) = bound_goal_elf.clone() {
        let cancel = cancel.clone();
        let deadline = started_mono.checked_add(request.build_timeout);
        tokio::task::spawn_blocking(move || {
            let meta = match std::fs::metadata(&path) {
                Ok(meta) if meta.is_file() => meta,
                Ok(_) => return Ok(None),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(source) => return Err(PinaraError::FileIo { path, source }),
            };
            let sha256 = if require_elf_update {
                Some(sha256_hex(&crate::persistence::read_file_bounded_sync(
                    &path,
                    crate::persistence::MAX_ARTIFACT_ELF_BYTES,
                    Some(&cancel),
                    deadline,
                )?))
            } else {
                None
            };
            Ok(Some(PreBuildMakeElf {
                modified: meta.modified().ok(),
                sha256,
            }))
        })
        .await
        .map_err(|err| PinaraError::InvalidState(err.to_string()))
        .and_then(|result| result)
    } else {
        Ok(None)
    };
    let pre_build_elf = match pre_build_elf {
        Ok(state) => state,
        Err(err) => {
            return make_make_failure(
                request,
                identity,
                effective_goal,
                build_dir_abs,
                BuildFailureKind::ArtifactVerificationFailed,
                err.to_string(),
                started_wall_ms,
                started_mono,
                String::new(),
                None,
                None,
                DiagnosticCollection::default(),
                total_dropped_chunks,
            );
        }
    };
    let pre_build_flash_img = crate::cmake::build::inspect_pre_build_flash_image(
        request.flash_config.as_ref(),
        &clean_ws,
        &build_dir_abs,
        cancel.clone(),
        started_mono.checked_add(request.build_timeout),
    )
    .await;

    emit_phase(BuildStage::Build);
    let jobs = request.parallel_jobs.max(1);
    let mut args = vec![
        OsString::from("-C"),
        makefile_dir.as_os_str().to_os_string(),
        OsString::from("-f"),
        makefile_name.clone(),
        OsString::from(format!("-j{jobs}")),
    ];
    args.extend(make_var_args.iter().cloned());
    if force_rebuild {
        args.push(OsString::from("--always-make"));
        // CubeMX's directory recipe uses plain mkdir and must not run again for an existing directory.
        if build_dir_abs.is_dir() {
            args.push(OsString::from(format!(
                "--old-file={}",
                fresh_project
                    .build_dir_from_makefile
                    .to_string_lossy()
                    .replace('\\', "/")
            )));
        }
    }
    args.push(OsString::from(&effective_goal));
    let cmd_display = format!(
        "\"{}\" {}",
        make_exe.display(),
        args.iter()
            .map(|arg| arg.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ")
    );

    emit_sys_log(
        BuildStage::Build,
        pinara_core::tr!(
            "engine.providers.make_log_start",
            task_id = request.task_id.0,
            cmd = &cmd_display
        ),
    );

    let mut proc_req = ProcessRequest::new(request.task_id, make_exe, makefile_dir.clone())
        .args(args)
        .timeout(Some(request.build_timeout));
    proc_req.workspace_id = request.workspace_id;
    proc_req.workspace_epoch = request.workspace_epoch;
    for (k, v) in env_overrides {
        proc_req.environment_overrides.insert(k, v);
    }

    let (proc_res, dropped) = run_process_with_batched_logs(
        proc_req,
        BuildStage::Build,
        request.log_batch_interval,
        cancel.clone(),
        log_tx.clone(),
    )
    .await;
    total_dropped_chunks = total_dropped_chunks.saturating_add(dropped);

    match proc_res.status {
        ProcessExitStatus::Cancelled => {
            return make_make_cancelled(
                request,
                identity,
                effective_goal,
                build_dir_abs,
                BuildStage::Build,
                started_wall_ms,
                started_mono,
                cmd_display,
                Some(proc_res),
                total_dropped_chunks,
            );
        }
        ProcessExitStatus::TimedOut => {
            return make_make_timed_out(
                request,
                identity,
                effective_goal,
                build_dir_abs,
                BuildStage::Build,
                started_wall_ms,
                started_mono,
                cmd_display,
                Some(proc_res),
                total_dropped_chunks,
            );
        }
        ProcessExitStatus::SpawnFailed(ref msg) => {
            let headline = pinara_core::tr!(
                "core.build.classify_spawn_failed",
                stage = BuildStage::Build.label(),
                err = msg
            );
            return make_make_failure(
                request,
                identity,
                effective_goal,
                build_dir_abs,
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
        ProcessExitStatus::Terminated => {
            let diagnostics = extract_keil_or_make_diagnostics(
                clean_ws,
                makefile_dir,
                build_dir_abs.clone(),
                &proc_res.stdout,
                &proc_res.stderr,
                true,
                DiagnosticToolchainHint::Gnu,
            )
            .await;
            let headline = pinara_core::tr!(
                "core.build.classify_terminated",
                stage = BuildStage::Build.label()
            );
            return make_make_failure(
                request,
                identity,
                effective_goal,
                build_dir_abs,
                BuildFailureKind::CompileFailed,
                headline,
                started_wall_ms,
                started_mono,
                cmd_display,
                None,
                Some(proc_res),
                diagnostics,
                total_dropped_chunks,
            );
        }
        ProcessExitStatus::Exited(code) if code != 0 => {
            let diagnostics = extract_keil_or_make_diagnostics(
                clean_ws,
                makefile_dir,
                build_dir_abs.clone(),
                &proc_res.stdout,
                &proc_res.stderr,
                true,
                DiagnosticToolchainHint::Gnu,
            )
            .await;
            let detail = first_make_error_detail(&diagnostics, &proc_res.stdout, &proc_res.stderr);
            let has_link_err = diagnostics.items.iter().any(|d| {
                d.phase == DiagnosticPhase::Link && d.severity == DiagnosticSeverity::Error
            });
            let headline = pinara_core::tr!(
                "engine.providers.make_failed_headline",
                code = code,
                detail = detail
            );
            emit_sys_log(BuildStage::Build, headline.clone());
            return make_make_failure(
                request,
                identity,
                effective_goal,
                build_dir_abs,
                if has_link_err {
                    BuildFailureKind::LinkFailed
                } else {
                    BuildFailureKind::CompileFailed
                },
                headline,
                started_wall_ms,
                started_mono,
                cmd_display,
                Some(code),
                Some(proc_res),
                diagnostics,
                total_dropped_chunks,
            );
        }
        ProcessExitStatus::Exited(_) => {}
    }

    let diagnostics = extract_keil_or_make_diagnostics(
        clean_ws.clone(),
        makefile_dir.clone(),
        build_dir_abs.clone(),
        &proc_res.stdout,
        &proc_res.stderr,
        false,
        DiagnosticToolchainHint::Gnu,
    )
    .await;

    emit_phase(BuildStage::VerifyOutput);
    let finished_wall_ms;
    let mut verified_elf = None;
    let mut artifact = None;

    // Strictly certify & snapshot firmware ONLY when `effective_goal` is confirmed to depend on a unique `.elf`.
    // Utility/directory goals (e.g. `build:`) succeed as Make tasks without certifying any residual `.elf` on disk!
    if let Some(expected_elf_abs) = bound_goal_elf {
        let verify_cancel = cancel.clone();
        let deadline = started_mono.checked_add(request.build_timeout);
        let verified_res = tokio::task::spawn_blocking(move || {
            verify_embedded_elf_sync(
                &expected_elf_abs,
                pre_build_elf,
                require_elf_update,
                &verify_cancel,
                deadline,
            )
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);

        let (elf, elf_updated_this_run) = match verified_res {
            Ok((elf, updated)) => {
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
                (elf, updated)
            }
            Err(err_msg) => {
                emit_sys_log(BuildStage::VerifyOutput, err_msg.clone());
                return make_make_failure(
                    request,
                    identity,
                    effective_goal,
                    build_dir_abs,
                    BuildFailureKind::ArtifactVerificationFailed,
                    err_msg,
                    started_wall_ms,
                    started_mono,
                    cmd_display,
                    Some(0),
                    Some(proc_res),
                    diagnostics,
                    total_dropped_chunks,
                );
            }
        };

        finished_wall_ms = current_unix_ms();
        if let Some(store) = request.artifact_store.clone() {
            let diag_summary: DiagnosticsSummary = diagnostics.to_summary();
            let effective_gcc = fresh_project.resolve_effective_arm_gcc(
                &makefile_dir,
                request.toolchains.arm_gcc_executable.as_deref(),
                std::env::var_os("GCC_PATH").as_deref(),
            );
            let tc_fp = sha256_hex(
                format!(
                    "makefile|{}|{}",
                    effective_gcc
                        .as_ref()
                        .map(|p| p.to_string_lossy())
                        .unwrap_or_default(),
                    request
                        .toolchains
                        .gnu_make_executable
                        .as_ref()
                        .map(|p| p.to_string_lossy())
                        .unwrap_or_default()
                )
                .as_bytes(),
            );
            let cfg_digest = sha256_hex(identity.display_summary().as_bytes());
            let target_label = fresh_project
                .target_name
                .clone()
                .unwrap_or_else(|| effective_goal.clone());
            let mut input = ArtifactCaptureInput {
                artifact_id: format!("art-{finished_wall_ms}-{}", request.task_id.0),
                workspace_root: clean_ws,
                target_identity: Some(identity.clone()),
                target_id: Some(effective_goal.clone()),
                target_name: Some(target_label),
                configure_preset: format!("Makefile ({effective_goal})"),
                toolchain_fingerprint: tc_fp,
                configuration_digest: cfg_digest,
                build_directory: build_dir_abs.clone(),
                original_elf_path: elf.path.clone(),
                build_started_at_ms: started_wall_ms,
                build_finished_at_ms: finished_wall_ms,
                source_state: SourceStateSummary {
                    configured_this_run: false,
                    modified_during_build: false,
                },
                diagnostics: diag_summary,
                build_configuration: Some(effective_goal.clone()),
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
                    elf_updated_this_run,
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
                    return make_make_failure(
                        request,
                        identity,
                        effective_goal,
                        build_dir_abs,
                        BuildFailureKind::ArtifactSnapshotFailed,
                        err_msg,
                        started_wall_ms,
                        started_mono,
                        cmd_display,
                        Some(0),
                        Some(proc_res),
                        diagnostics,
                        total_dropped_chunks,
                    );
                }
            }
        }
        verified_elf = Some(elf);
    } else {
        emit_sys_log(
            BuildStage::VerifyOutput,
            pinara_core::tr!(
                "engine.providers.make_goal_no_elf_notice",
                goal = &effective_goal
            ),
        );
        finished_wall_ms = current_unix_ms();
    }

    if verified_elf.is_some() {
        let save_inputs = async {
            tokio::fs::create_dir_all(&build_dir_abs).await?;
            tokio::fs::write(&inputs_path, &build_inputs).await
        }
        .await;
        if let Err(source) = save_inputs {
            return make_make_failure(
                request,
                identity,
                effective_goal,
                build_dir_abs,
                BuildFailureKind::ConfigureFailed,
                PinaraError::FileIo {
                    path: inputs_path,
                    source,
                }
                .to_string(),
                started_wall_ms,
                started_mono,
                cmd_display,
                Some(0),
                Some(proc_res),
                diagnostics,
                total_dropped_chunks,
            );
        }
    }

    emit_phase(BuildStage::Completed);
    let build_status = if diagnostics.warning_count() > 0 {
        BuildStatus::SucceededWithWarnings
    } else {
        BuildStatus::Succeeded
    };
    let summary = BuildRunSummary {
        task_id: request.task_id,
        workspace_id: request.workspace_id,
        workspace_epoch: request.workspace_epoch,
        action: request.action,
        target_identity: Some(identity),
        preset_name: format!("Makefile ({effective_goal})"),
        target_name: fresh_project.target_name.clone().or(Some(effective_goal)),
        build_dir: build_dir_abs,
        parallel_jobs: jobs,
        configured_this_run: false,
        status: build_status,
        started_at_ms: started_wall_ms,
        finished_at_ms: finished_wall_ms,
        duration_ms: started_mono.elapsed().as_millis() as u64,
        command_line_display: cmd_display,
        exit_code: Some(0),
        verified_elf,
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
        dropped_log_chunks: total_dropped_chunks,
    }
}

struct PreBuildMakeElf {
    modified: Option<SystemTime>,
    sha256: Option<String>,
}

fn verify_embedded_elf_sync(
    path: &Path,
    before: Option<PreBuildMakeElf>,
    require_update: bool,
    cancel: &CancelToken,
    deadline: Option<Instant>,
) -> Result<(ElfFormatSummary, bool), String> {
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
    let mut buf = [0u8; 64];
    let mut file = std::fs::File::open(path).map_err(|e| {
        pinara_core::tr!(
            "engine.providers.elf_invalid_header",
            path = path.display(),
            reason = e
        )
    })?;
    let n = file.read(&mut buf).map_err(|e| {
        pinara_core::tr!(
            "engine.providers.elf_invalid_header",
            path = path.display(),
            reason = e
        )
    })?;
    let Some(hdr) = parse_elf_header_bytes(&buf[..n]) else {
        return Err(pinara_core::tr!(
            "engine.providers.elf_invalid_header",
            path = path.display(),
            reason = "missing 0x7fELF magic"
        ));
    };
    if hdr.is_64bit {
        return Err(pinara_core::tr!(
            "engine.providers.elf_invalid_header",
            path = path.display(),
            reason = "expected 32-bit embedded ELF image, got 64-bit ELF"
        ));
    }
    let post_mtime = meta.modified().ok();
    let pre_build_mtime = before.as_ref().and_then(|state| state.modified);
    let mtime_changed = match (pre_build_mtime, post_mtime) {
        (Some(before), Some(after)) => Some(after != before),
        (None, Some(_)) => Some(true),
        _ => None,
    };
    let mut updated = before.is_none()
        || matches!((pre_build_mtime, post_mtime), (Some(pre), Some(post)) if pre != post);
    if require_update && !updated {
        let bytes = crate::persistence::read_file_bounded_sync(
            path,
            crate::persistence::MAX_ARTIFACT_ELF_BYTES,
            Some(cancel),
            deadline,
        )
        .map_err(|err| err.to_string())?;
        let previous_sha256 = before.as_ref().and_then(|state| state.sha256.as_deref());
        updated = previous_sha256.is_some_and(|previous| previous != sha256_hex(&bytes));
        if !updated {
            return Err(pinara_core::tr!(
                "engine.providers.make_unchanged_output",
                path = path.display()
            ));
        }
    }
    Ok((
        ElfFormatSummary {
            path: strip_windows_verbatim_prefix(path),
            byte_len: meta.len(),
            is_64bit: hdr.is_64bit,
            little_endian: hdr.little_endian,
            machine: hdr.machine,
            machine_name: hdr.machine_name,
            mtime_changed,
        },
        updated,
    ))
}

fn first_make_error_detail(
    diagnostics: &DiagnosticCollection,
    stdout: &[u8],
    stderr: &[u8],
) -> String {
    if let Some(err) = diagnostics
        .items
        .iter()
        .find(|d| d.severity == DiagnosticSeverity::Error)
    {
        return err.message.clone();
    }
    let err_str = crate::platform::decode_process_output_mixed(stderr);
    if let Some(line) = err_str.lines().rev().find(|l| !l.trim().is_empty()) {
        return line.trim().to_string();
    }
    let out_str = crate::platform::decode_process_output_mixed(stdout);
    out_str
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().to_string())
        .unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
fn make_make_failure(
    request: &MakefileBuildRequest,
    identity: BuildTargetIdentity,
    goal: String,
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
        preset_name: format!("Makefile ({goal})"),
        target_name: request.project.target_name.clone().or(Some(goal)),
        build_dir,
        parallel_jobs: request.parallel_jobs.max(1),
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
fn make_make_cancelled(
    request: &MakefileBuildRequest,
    identity: BuildTargetIdentity,
    goal: String,
    build_dir: PathBuf,
    stage: BuildStage,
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
        preset_name: format!("Makefile ({goal})"),
        target_name: request.project.target_name.clone().or(Some(goal)),
        build_dir,
        parallel_jobs: request.parallel_jobs.max(1),
        configured_this_run: false,
        status: BuildStatus::Cancelled { stage },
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

#[allow(clippy::too_many_arguments)]
fn make_make_timed_out(
    request: &MakefileBuildRequest,
    identity: BuildTargetIdentity,
    goal: String,
    build_dir: PathBuf,
    stage: BuildStage,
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
        preset_name: format!("Makefile ({goal})"),
        target_name: request.project.target_name.clone().or(Some(goal)),
        build_dir,
        parallel_jobs: request.parallel_jobs.max(1),
        configured_this_run: false,
        status: BuildStatus::TimedOut { stage },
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
