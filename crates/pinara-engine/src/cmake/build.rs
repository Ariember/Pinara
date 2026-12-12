use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use pinara_core::{
    BuildActionKind, BuildFailureKind, BuildLogStream, BuildRunSummary, BuildStage, BuildStatus,
    BuildTargetIdentity, CmakeBuildPreset, CmakeConfigurePreset, CmakeFileApiSnapshot,
    CmakeToolchainVerification, ConfigureDecision, DebugUnavailableReason, DiagnosticCollection,
    DiagnosticsSummary, ElfFormatSummary, FilePathKey, FlashImageFormat, LinkerOverflowReport,
    MemoryLayoutSpec, PinaraError, ProcessExitStatus, ProcessOutputChunk, ProcessRequest,
    ProcessResult, ProjectFlashConfig, SourceStateSummary, TaskId, WorkspaceEpoch, WorkspaceId,
    classify_build_failure, extract_linker_overflows, format_memory_bytes, format_memory_delta,
    parse_build_diagnostics, parse_elf_header_bytes, sha256_hex, strip_windows_verbatim_prefix,
};
use tokio::sync::mpsc;

use crate::cmake::{read_file_api_reply, write_file_api_query};
use crate::persistence::{
    ArtifactCaptureInput, ArtifactStore, FlashImageCaptureInput, current_unix_ms,
};
use crate::process::{CancelToken, ProcessRunner};

/// Default timeout for `cmake --build`.
pub const DEFAULT_CMAKE_BUILD_TIMEOUT: Duration = Duration::from_secs(600);
/// Default batch flush cadence (~20 Hz) for streaming build logs to the UI.
pub const DEFAULT_LOG_BATCH_INTERVAL: Duration = Duration::from_millis(50);
/// Flush early if this many chunks accumulate within a single 50 ms window.
pub const DEFAULT_LOG_BATCH_MAX_CHUNKS: usize = 32;

#[derive(Debug, Clone)]
struct ActiveBuildLock {
    task_id: TaskId,
    operation: String,
}

/// Process-wide mutual-exclusion registry guaranteeing at most one active configure/build
/// per normalized CMake build directory at any instant.
#[derive(Debug, Default, Clone)]
pub struct BuildDirLockRegistry {
    locks: Arc<Mutex<HashMap<FilePathKey, ActiveBuildLock>>>,
}

impl BuildDirLockRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attempts to acquire exclusive access to `build_dir` for `task_id`.
    /// Returns `PinaraError::BuildDirBusy` immediately if another task holds the same directory.
    pub fn try_acquire(
        &self,
        build_dir: &Path,
        task_id: TaskId,
        operation: impl Into<String>,
    ) -> Result<BuildDirGuard, PinaraError> {
        let clean = strip_windows_verbatim_prefix(build_dir);
        let key = FilePathKey::from_path(&clean);
        let mut guard = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(active) = guard.get(&key) {
            return Err(PinaraError::BuildDirBusy {
                build_dir: clean,
                active_task_id: active.task_id.0,
                active_operation: active.operation.clone(),
            });
        }
        guard.insert(
            key.clone(),
            ActiveBuildLock {
                task_id,
                operation: operation.into(),
            },
        );
        Ok(BuildDirGuard {
            locks: self.locks.clone(),
            key,
            task_id,
        })
    }

    /// Returns `(task_id, operation)` if `build_dir` is currently locked.
    pub fn active_lock(&self, build_dir: &Path) -> Option<(TaskId, String)> {
        let clean = strip_windows_verbatim_prefix(build_dir);
        let key = FilePathKey::from_path(&clean);
        let guard = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(&key).map(|a| (a.task_id, a.operation.clone()))
    }
}

/// RAII guard releasing the per-build-directory mutex automatically on completion, cancel, or drop.
pub struct BuildDirGuard {
    locks: Arc<Mutex<HashMap<FilePathKey, ActiveBuildLock>>>,
    key: FilePathKey,
    task_id: TaskId,
}

impl Drop for BuildDirGuard {
    fn drop(&mut self) {
        let mut guard = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        if guard
            .get(&self.key)
            .is_some_and(|active| active.task_id == self.task_id)
        {
            guard.remove(&self.key);
        }
    }
}

/// A single streamed output chunk tagged with pipeline stage and timestamp.
#[derive(Debug, Clone)]
pub struct BuildLogChunk {
    pub stage: BuildStage,
    pub stream: BuildLogStream,
    pub text_lossy: String,
    pub timestamp_ms: u64,
}

/// Batched log payload emitted at ~20 Hz over a bounded channel.
#[derive(Debug, Clone)]
pub struct BuildLogBatch {
    pub chunks: Vec<BuildLogChunk>,
    /// Cumulative channel losses for this build, including earlier stages.
    pub dropped_chunks: u64,
}

/// Critical build lifecycle events delivered over a dedicated channel separate from log batches
/// so completion, File API updates, and failures can never be dropped by log backpressure.
#[derive(Debug, Clone)]
pub enum BuildEvent {
    PhaseChanged(BuildStage),
    FileApiUpdated(Box<CmakeFileApiSnapshot>),
    Finished(Box<BuildRunOutcome>),
}

/// Full structured outcome of a `run_cmake_build_pipeline` execution.
#[derive(Debug, Clone)]
pub struct BuildRunOutcome {
    pub summary: BuildRunSummary,
    pub file_api: Option<CmakeFileApiSnapshot>,
    pub toolchain_verification: Option<CmakeToolchainVerification>,
    pub configure_result: Option<ProcessResult>,
    pub build_result: Option<ProcessResult>,
    pub diagnostics: DiagnosticCollection,
    pub linker_overflows: Vec<LinkerOverflowReport>,
    pub dropped_log_chunks: u64,
}

impl BuildRunOutcome {
    pub(crate) fn with_failure_details(
        mut self,
        exit_code: Option<i32>,
        diagnostics: DiagnosticCollection,
    ) -> Self {
        self.summary.exit_code = exit_code;
        if let Some(result) = &self.build_result {
            let output = format!("{}\n{}", result.stdout_lossy(), result.stderr_lossy());
            self.linker_overflows = extract_linker_overflows(&diagnostics, &output);
        }
        self.diagnostics = diagnostics;
        self
    }
}

pub(crate) fn first_diagnostic_or_tail(
    diagnostics: &DiagnosticCollection,
    stdout: &[u8],
    stderr: &[u8],
) -> String {
    if let Some(err) = diagnostics
        .items
        .iter()
        .find(|d| d.severity == pinara_core::DiagnosticSeverity::Error)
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

pub(crate) async fn capture_provider_artifact(
    store: ArtifactStore,
    mut input: ArtifactCaptureInput,
    pre_build_flash_img: Result<Option<PreBuildFlashImageCheck>, PinaraError>,
    elf_updated_this_run: bool,
    cancel: CancelToken,
    deadline: Option<Instant>,
    emit_sys_log: impl Fn(BuildStage, String),
) -> Result<pinara_core::BuildArtifact, String> {
    let a = tokio::task::spawn_blocking(move || {
        input.flash_image = resolve_post_build_flash_image(
            pre_build_flash_img?,
            elf_updated_this_run,
            &cancel,
            deadline,
        )?;
        store.capture_with_budget_sync(input, &cancel, deadline)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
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
    Ok(a)
}

fn verification_interruption(err: &PinaraError) -> Option<BuildStatus> {
    let stage = BuildStage::VerifyOutput;
    match err {
        PinaraError::Cancelled(_) => Some(BuildStatus::Cancelled { stage }),
        PinaraError::TimedOut(_) => Some(BuildStatus::TimedOut { stage }),
        _ => None,
    }
}

/// Parses CMake configure/build/link output into structured diagnostics and resolves relative/absolute
/// paths on a background blocking thread (zero UI-thread filesystem I/O).
///
/// Uses mixed UTF-8 / Windows ACP decoding for MinGW GCC/ld paths, plus a secondary ANSI-decoded
/// path-existence recovery pass for rare GBK byte sequences that are also accidentally valid UTF-8.
pub async fn extract_and_resolve_diagnostics(
    source_dir: PathBuf,
    build_dir: PathBuf,
    configure_result: Option<&ProcessResult>,
    build_result: Option<&ProcessResult>,
) -> DiagnosticCollection {
    extract_and_resolve_diagnostics_and_overflows(
        source_dir,
        build_dir,
        configure_result,
        build_result,
        false,
    )
    .await
    .0
}

async fn extract_and_resolve_diagnostics_and_overflows(
    source_dir: PathBuf,
    build_dir: PathBuf,
    configure_result: Option<&ProcessResult>,
    build_result: Option<&ProcessResult>,
    include_linker_overflows: bool,
) -> (DiagnosticCollection, Vec<LinkerOverflowReport>) {
    let cfg_out_bytes = configure_result
        .map(|r| r.stdout.clone())
        .unwrap_or_default();
    let cfg_err_bytes = configure_result
        .map(|r| r.stderr.clone())
        .unwrap_or_default();
    let cfg_failed = configure_result.is_some_and(|r| !r.is_success());

    let bld_out_bytes = build_result.map(|r| r.stdout.clone()).unwrap_or_default();
    let bld_err_bytes = build_result.map(|r| r.stderr.clone()).unwrap_or_default();
    let bld_failed = build_result.is_some_and(|r| !r.is_success());

    let clean_source = strip_windows_verbatim_prefix(&source_dir);
    let clean_build = strip_windows_verbatim_prefix(&build_dir);

    tokio::task::spawn_blocking(move || {
        let cfg_out_dual = crate::platform::decode_process_output_dual(&cfg_out_bytes);
        let cfg_err_dual = crate::platform::decode_process_output_dual(&cfg_err_bytes);
        let bld_out_dual = crate::platform::decode_process_output_dual(&bld_out_bytes);
        let bld_err_dual = crate::platform::decode_process_output_dual(&bld_err_bytes);

        let mut collection = parse_build_diagnostics(
            &cfg_out_dual.mixed,
            &cfg_err_dual.mixed,
            cfg_failed,
            &bld_out_dual.mixed,
            &bld_err_dual.mixed,
            bld_failed,
        );
        collection.resolve_paths(&clean_source, &clean_build, |p| p.is_file());

        // Secondary Windows ACP path recovery for GBK paths whose raw bytes are accidentally valid UTF-8
        // (e.g. GBK `目录` = C4 BF C2 BC -> UTF-8 `Ŀ¼`), strictly bound per raw log line (`P2-7`).
        let has_missing_path = collection.items.iter().any(|d| {
            (d.raw_path.is_some() && !d.path_exists)
                || d.related.iter().any(|r| !r.path_exists)
                || d.include_stack.iter().any(|r| !r.path_exists)
        });
        let has_non_ascii = [
            &cfg_out_bytes,
            &cfg_err_bytes,
            &bld_out_bytes,
            &bld_err_bytes,
        ]
        .iter()
        .any(|b| b.iter().any(|&byte| byte >= 0x80));

        if has_missing_path && has_non_ascii {
            let mut ansi_col = parse_build_diagnostics(
                &cfg_out_dual.ansi,
                &cfg_err_dual.ansi,
                cfg_failed,
                &bld_out_dual.ansi,
                &bld_err_dual.ansi,
                bld_failed,
            );
            ansi_col.resolve_paths(&clean_source, &clean_build, |p| p.is_file());

            let mut all_pairs = Vec::with_capacity(
                cfg_out_dual.line_pairs.len()
                    + cfg_err_dual.line_pairs.len()
                    + bld_out_dual.line_pairs.len()
                    + bld_err_dual.line_pairs.len(),
            );
            all_pairs.extend(cfg_out_dual.line_pairs);
            all_pairs.extend(cfg_err_dual.line_pairs);
            all_pairs.extend(bld_out_dual.line_pairs);
            all_pairs.extend(bld_err_dual.line_pairs);
            crate::platform::recover_diagnostics_from_ansi_line_candidates(
                &mut collection,
                &ansi_col,
                &all_pairs,
            );
        }

        let overflows = if include_linker_overflows {
            let mut raw =
                String::with_capacity(bld_out_dual.mixed.len() + bld_err_dual.mixed.len() + 2);
            raw.push_str(&bld_out_dual.mixed);
            if !raw.is_empty() && !raw.ends_with('\n') {
                raw.push('\n');
            }
            raw.push_str(&bld_err_dual.mixed);
            extract_linker_overflows(&collection, &raw)
        } else {
            Vec::new()
        };

        (collection, overflows)
    })
    .await
    .unwrap_or_default()
}

/// Input request for `run_cmake_build_pipeline`.
#[derive(Debug, Clone)]
pub struct CmakeBuildRequest {
    pub task_id: TaskId,
    pub workspace_id: WorkspaceId,
    pub workspace_epoch: WorkspaceEpoch,
    pub action: BuildActionKind,
    pub frontend: super::BuildFrontend,
    pub source_dir: PathBuf,
    pub preset: CmakeConfigurePreset,
    pub build_preset: Option<CmakeBuildPreset>,
    pub target_name: Option<String>,
    pub parallel_jobs: usize,
    pub configure_timeout: Duration,
    pub build_timeout: Duration,
    pub log_batch_interval: Duration,
    /// Optional explicit toolchain/generator binary directories prepended to child `PATH`
    /// so CMake configure & build find workbench-configured Ninja / Arm GCC without mutating global `PATH`.
    pub extra_path_dirs: Vec<PathBuf>,
    /// When set, a verified ELF is snapshotted into this store (B-03).
    pub artifact_store: Option<ArtifactStore>,
    /// Optional target chip memory layout for static Flash/RAM capacity & percentage accounting (`A2-01`).
    pub memory_layout: MemoryLayoutSpec,
    /// Optional project `[flash]` image binding configuration (`D2-02`).
    pub flash_config: Option<ProjectFlashConfig>,
}

impl CmakeBuildRequest {
    pub fn new(
        task_id: TaskId,
        workspace_id: WorkspaceId,
        workspace_epoch: WorkspaceEpoch,
        action: BuildActionKind,
        frontend: impl Into<super::BuildFrontend>,
        source_dir: PathBuf,
        preset: CmakeConfigurePreset,
    ) -> Self {
        let frontend = frontend.into();
        Self {
            task_id,
            workspace_id,
            workspace_epoch,
            action,
            configure_timeout: frontend.configure_timeout(),
            frontend,
            source_dir,
            preset,
            build_preset: None,
            target_name: None,
            parallel_jobs: 4,
            build_timeout: DEFAULT_CMAKE_BUILD_TIMEOUT,
            log_batch_interval: DEFAULT_LOG_BATCH_INTERVAL,
            extra_path_dirs: Vec::new(),
            artifact_store: None,
            memory_layout: MemoryLayoutSpec::default(),
            flash_config: None,
        }
    }

    fn apply_extra_path_dirs(&self, proc_req: &mut ProcessRequest) {
        prepend_extra_path_dirs(&self.extra_path_dirs, proc_req);
    }
}

pub(crate) fn prepend_extra_path_dirs(extra_path_dirs: &[PathBuf], proc_req: &mut ProcessRequest) {
    if extra_path_dirs.is_empty() {
        return;
    }
    let mut dirs: Vec<PathBuf> = extra_path_dirs
        .iter()
        .filter(|d| d.is_dir())
        .map(|d| strip_windows_verbatim_prefix(d))
        .collect();
    if dirs.is_empty() {
        return;
    }
    let base_path = proc_req
        .environment_overrides
        .get(&OsString::from("PATH"))
        .cloned()
        .or_else(|| std::env::var_os("PATH"));
    if let Some(existing) = base_path {
        for entry in std::env::split_paths(&existing) {
            if !entry.as_os_str().is_empty() {
                dirs.push(entry);
            }
        }
    }
    if let Ok(joined) = std::env::join_paths(dirs) {
        proc_req
            .environment_overrides
            .insert(OsString::from("PATH"), joined);
    }
}

/// Assesses whether a preset's build directory can be built incrementally, needs configure,
/// or contains an incompatible `CMakeCache.txt` (different source dir, generator, or toolchain).
///
/// Strictly read-only: NEVER modifies or deletes `build_dir`.
pub fn assess_configure_necessity_sync(
    source_dir: &Path,
    preset: &CmakeConfigurePreset,
) -> ConfigureDecision {
    assess_configure_necessity_with_toolchain_sync(
        source_dir,
        preset,
        preset.binary_dir.as_deref(),
        None,
    )
}

pub fn assess_configure_necessity_with_toolchain_sync(
    source_dir: &Path,
    preset: &CmakeConfigurePreset,
    effective_build_dir: Option<&Path>,
    gnu_toolchain: Option<&super::ResolvedGnuToolchain>,
) -> ConfigureDecision {
    let clean_source = strip_windows_verbatim_prefix(source_dir);
    let Some(build_dir) = effective_build_dir.or(preset.binary_dir.as_deref()) else {
        return ConfigureDecision::NeedsConfigure {
            reason: pinara_core::tr!("engine.cmake.assess_missing_binary_dir", name = preset.name),
        };
    };

    let cache_path = build_dir.join("CMakeCache.txt");
    if !cache_path.is_file() {
        return ConfigureDecision::NeedsConfigure {
            reason: pinara_core::tr!("engine.cmake.assess_no_cache").to_string(),
        };
    }

    let cache_entries = match super::read_cmake_cache_text(&cache_path) {
        Ok(content) => parse_cmake_cache_entries(&content),
        Err(err) => {
            return ConfigureDecision::NeedsConfigure {
                reason: pinara_core::tr!("engine.cmake.assess_read_cache_failed", err = err),
            };
        }
    };

    let environment = gnu_toolchain.map(super::ResolvedGnuToolchain::effective_environment_map);
    let requires_preset_marker = match validate_cached_preset(
        &clean_source,
        build_dir,
        &preset.name,
        environment.as_ref(),
        &cache_entries,
    ) {
        Ok(recorded) => recorded,
        Err(err) => {
            return ConfigureDecision::IncompatibleBuildDir {
                reason: err.to_string(),
            };
        }
    };

    // 1. Check incompatible source directory
    if let Some(cached_source) = cache_entries.get("CMAKE_HOME_DIRECTORY")
        && !cached_source.trim().is_empty()
    {
        let cached_key = FilePathKey::from_path(Path::new(cached_source));
        let expected_key = FilePathKey::from_path(&clean_source);
        if cached_key != expected_key {
            return ConfigureDecision::IncompatibleBuildDir {
                reason: pinara_core::tr!(
                    "engine.cmake.assess_source_mismatch",
                    cached = cached_source,
                    current = clean_source.display()
                ),
            };
        }
    }

    // 2. Check incompatible generator
    if let Some(expected_gen) = preset.generator.as_deref()
        && let Some(cached_gen) = cache_entries.get("CMAKE_GENERATOR")
        && !cached_gen.trim().is_empty()
        && !cached_gen.eq_ignore_ascii_case(expected_gen.trim())
    {
        return ConfigureDecision::IncompatibleBuildDir {
            reason: pinara_core::tr!(
                "engine.cmake.assess_generator_mismatch",
                cached = cached_gen,
                preset = preset.name,
                expected = expected_gen
            ),
        };
    }

    // 3. Check incompatible toolchain file
    if let Some(expected_tc) = preset.toolchain_file.as_deref()
        && let Some(cached_tc) = cache_entries.get("CMAKE_TOOLCHAIN_FILE")
        && !cached_tc.trim().is_empty()
    {
        let cached_tc_path = Path::new(cached_tc);
        let cached_abs = if cached_tc_path.is_absolute() {
            cached_tc_path.to_path_buf()
        } else {
            build_dir.join(cached_tc_path)
        };
        if FilePathKey::from_path(&cached_abs) != FilePathKey::from_path(expected_tc) {
            return ConfigureDecision::IncompatibleBuildDir {
                reason: pinara_core::tr!(
                    "engine.cmake.assess_toolchain_mismatch",
                    cached = cached_tc,
                    preset = preset.name,
                    expected = expected_tc.display()
                ),
            };
        }
    }

    // 3b. Check locked C compiler & Ninja (`CMAKE_MAKE_PROGRAM`) consistency when `ResolvedGnuToolchain` is active (`T2-03`).
    if let Some(tc) = gnu_toolchain {
        if let Some(prof) = &tc.profile
            && let Some(cached_cc) = cache_entries.get("CMAKE_C_COMPILER")
            && !cached_cc.trim().is_empty()
        {
            let norm_cc = if cfg!(windows) {
                cached_cc.replace('/', "\\")
            } else {
                cached_cc.clone()
            };
            if FilePathKey::from_path(Path::new(&norm_cc))
                != FilePathKey::from_path(&prof.compiler_c)
            {
                return ConfigureDecision::IncompatibleBuildDir {
                    reason: pinara_core::tr!(
                        "engine.cmake.assess_compiler_mismatch",
                        cached = cached_cc,
                        expected = prof.compiler_c.display()
                    ),
                };
            }
        }
        let effective_gen = preset
            .generator
            .as_deref()
            .or_else(|| cache_entries.get("CMAKE_GENERATOR").map(String::as_str))
            .unwrap_or("");
        if effective_gen.to_ascii_lowercase().contains("ninja")
            && let Some(expected_ninja) = &tc.ninja_executable
            && let Some(cached_make) = cache_entries.get("CMAKE_MAKE_PROGRAM")
            && !cached_make.trim().is_empty()
        {
            let norm_make = if cfg!(windows) {
                cached_make.replace('/', "\\")
            } else {
                cached_make.clone()
            };
            if FilePathKey::from_path(Path::new(&norm_make))
                != FilePathKey::from_path(expected_ninja)
            {
                return ConfigureDecision::NeedsConfigure {
                    reason: pinara_core::tr!(
                        "engine.cmake.assess_make_program_mismatch",
                        cached = cached_make,
                        expected = expected_ninja.display()
                    ),
                };
            }
        }
    }

    // 4. Verify Ninja build file exists when generator is Ninja
    let effective_gen = preset
        .generator
        .as_deref()
        .or_else(|| cache_entries.get("CMAKE_GENERATOR").map(String::as_str))
        .unwrap_or("");
    if effective_gen.eq_ignore_ascii_case("Ninja") && !build_dir.join("build.ninja").is_file() {
        return ConfigureDecision::NeedsConfigure {
            reason: pinara_core::tr!("engine.cmake.assess_missing_build_ninja").to_string(),
        };
    }

    // 5. Verify matching client-pinara File API reply exists
    let snapshot = match super::file_api::read_file_api_reply_for_checked_preset_sync(
        &clean_source,
        build_dir,
        Some(preset.name.clone()),
        requires_preset_marker,
    ) {
        Ok(Some(snap)) => snap,
        Ok(None) => {
            return ConfigureDecision::NeedsConfigure {
                reason: pinara_core::tr!("engine.cmake.assess_missing_file_api").to_string(),
            };
        }
        Err(err) => {
            return ConfigureDecision::NeedsConfigure {
                reason: pinara_core::tr!("engine.cmake.assess_invalid_file_api", err = err),
            };
        }
    };

    // 5b. Verify cached File API `toolchains-v1` (C/CXX/ASM) and `cache-v2` (`CMAKE_MAKE_PROGRAM`)
    // match the locked GNU toolchain before allowing any cached incremental build (`P1-3`).
    if let Some(tc) = gnu_toolchain {
        let verif = snapshot
            .verify_gnu_toolchain_consistency(tc.profile.as_ref(), tc.ninja_executable.as_deref());
        if !verif.is_fully_consistent() {
            let reason = verif.discrepancy_messages().join("; ");
            let has_compiler_mismatch = verif.c_status.is_mismatch()
                || verif
                    .cxx_status
                    .as_ref()
                    .is_some_and(pinara_core::ToolchainConsistencyStatus::is_mismatch)
                || verif
                    .asm_status
                    .as_ref()
                    .is_some_and(pinara_core::ToolchainConsistencyStatus::is_mismatch);
            if has_compiler_mismatch {
                return ConfigureDecision::IncompatibleBuildDir { reason };
            }
            return ConfigureDecision::NeedsConfigure { reason };
        }
    }

    // 6. Check if CMakeLists.txt / presets / toolchain file changed since CMakeCache.txt mtime
    let cache_mtime = std::fs::metadata(&cache_path)
        .and_then(|m| m.modified())
        .ok();
    if let Some(cache_mtime) = cache_mtime {
        let mut watch_inputs = vec![
            clean_source.join("CMakeLists.txt"),
            clean_source.join("CMakePresets.json"),
            clean_source.join("CMakeUserPresets.json"),
        ];
        if let Some(tc) = &preset.toolchain_file {
            watch_inputs.push(tc.clone());
        }
        for rel in &snapshot.cmake_files {
            let p = Path::new(rel);
            if !p.is_absolute() {
                watch_inputs.push(clean_source.join(p));
            }
        }
        for input in watch_inputs {
            if let Ok(meta) = std::fs::metadata(&input)
                && let Ok(mtime) = meta.modified()
                && mtime > cache_mtime
            {
                let display = input
                    .strip_prefix(&clean_source)
                    .unwrap_or(&input)
                    .display()
                    .to_string();
                return ConfigureDecision::NeedsConfigure {
                    reason: pinara_core::tr!("engine.cmake.assess_config_updated", path = display),
                };
            }
        }
    }

    ConfigureDecision::UpToDate
}

fn matching_build_preset<'a>(
    preset: &CmakeConfigurePreset,
    build_preset: Option<&'a CmakeBuildPreset>,
) -> Option<&'a CmakeBuildPreset> {
    build_preset.filter(|bp| {
        !bp.hidden
            && bp.condition_status.is_enabled()
            && bp.configure_preset.as_deref() == Some(preset.name.as_str())
    })
}

fn build_configuration<'a>(
    preset: &'a CmakeConfigurePreset,
    build_preset: Option<&'a CmakeBuildPreset>,
    snapshot: &'a CmakeFileApiSnapshot,
) -> Option<&'a str> {
    if !snapshot.generator_multi_config {
        return None;
    }
    let explicit = match matching_build_preset(preset, build_preset) {
        Some(bp) => bp.configuration.as_deref(),
        None => preset.build_type(),
    };
    explicit.filter(|value| !value.is_empty()).or_else(|| {
        if snapshot.generator_name == "Ninja Multi-Config" {
            snapshot
                .cache_summary
                .get("CMAKE_DEFAULT_BUILD_TYPE")
                .filter(|value| !value.is_empty())
                .or_else(|| snapshot.configurations.first())
                .map(String::as_str)
        } else {
            Some("Debug")
        }
    })
}

/// Builds the exact `cmake --build ...` argv array (never uses shell concatenation).
pub fn build_cmake_build_args(
    preset: &CmakeConfigurePreset,
    build_preset: Option<&CmakeBuildPreset>,
    build_dir: &Path,
    target_name: Option<&str>,
    parallel_jobs: usize,
    clean_first: bool,
    configuration: Option<&str>,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![OsString::from("--build")];

    let matching_bp = matching_build_preset(preset, build_preset);
    let uses_isolated_build_dir = preset
        .binary_dir
        .as_ref()
        .is_none_or(|orig| FilePathKey::from_path(orig) != FilePathKey::from_path(build_dir));

    if let Some(bp) = matching_bp
        && !uses_isolated_build_dir
    {
        args.push(OsString::from("--preset"));
        args.push(OsString::from(&bp.name));
    } else {
        args.push(OsString::from(build_dir));
    }
    if let Some(configuration) = configuration {
        args.push(OsString::from("--config"));
        args.push(OsString::from(configuration));
    }

    if let Some(target) = target_name
        && !target.trim().is_empty()
    {
        args.push(OsString::from("--target"));
        args.push(OsString::from(target));
    } else if uses_isolated_build_dir
        && let Some(bp) = matching_bp
        && !bp.targets.is_empty()
    {
        args.push(OsString::from("--target"));
        for t in &bp.targets {
            args.push(OsString::from(t));
        }
    }

    if clean_first || (uses_isolated_build_dir && matching_bp.is_some_and(|bp| bp.clean_first)) {
        args.push(OsString::from("--clean-first"));
    }

    if uses_isolated_build_dir && let Some(bp) = matching_bp {
        if bp.verbose {
            args.push(OsString::from("--verbose"));
        }
        if let Some(rpr) = bp
            .resolve_package_references
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            args.push(OsString::from(format!(
                "--resolve-package-references={rpr}"
            )));
        }
    }

    args.push(OsString::from("--parallel"));
    args.push(OsString::from(parallel_jobs.max(1).to_string()));

    if uses_isolated_build_dir
        && let Some(bp) = matching_bp
        && !bp.native_tool_options.is_empty()
    {
        args.push(OsString::from("--"));
        for opt in &bp.native_tool_options {
            args.push(OsString::from(opt));
        }
    }
    args
}

/// Runs the complete CMake configure/build pipeline in the background:
/// 1. Acquires per-build-directory mutex (`BuildDirLockRegistry`);
/// 2. Evaluates configure necessity & checks incompatible `CMakeCache.txt` without deleting old dirs;
/// 3. Runs `cmake --preset` (with pre-written `client-pinara/query.json`) when needed;
/// 4. Reads matching `client-pinara` File API snapshot and validates target selection;
/// 5. Runs `cmake --build` with `--parallel`, streaming logs in ~20 Hz batches;
/// 6. Verifies produced ELF file exists, is readable, and has valid ELF header (allowing unchanged
///    mtime on incremental no-op builds);
/// 7. Emits critical `BuildEvent::Finished` on the dedicated state channel (never dropped by logs).
pub async fn run_cmake_build_pipeline(
    request: CmakeBuildRequest,
    lock_registry: BuildDirLockRegistry,
    cancel: CancelToken,
    event_tx: mpsc::UnboundedSender<BuildEvent>,
    log_tx: mpsc::Sender<BuildLogBatch>,
) -> BuildRunOutcome {
    let source_dir = request.source_dir.clone();
    let mut outcome =
        run_cmake_build_pipeline_inner(request, lock_registry, cancel, &event_tx, log_tx).await;
    let is_failed = matches!(outcome.summary.status, BuildStatus::Failed { .. });
    let (diagnostics, linker_overflows) = extract_and_resolve_diagnostics_and_overflows(
        source_dir,
        outcome.summary.build_dir.clone(),
        outcome.configure_result.as_ref(),
        outcome.build_result.as_ref(),
        is_failed,
    )
    .await;
    outcome.diagnostics = diagnostics;
    outcome.linker_overflows = linker_overflows;
    let _ = event_tx.send(BuildEvent::Finished(Box::new(outcome.clone())));
    outcome
}

async fn run_cmake_build_pipeline_inner(
    mut request: CmakeBuildRequest,
    lock_registry: BuildDirLockRegistry,
    cancel: CancelToken,
    event_tx: &mpsc::UnboundedSender<BuildEvent>,
    log_tx: mpsc::Sender<BuildLogBatch>,
) -> BuildRunOutcome {
    let started_wall_ms = current_unix_ms();
    let started_mono = Instant::now();
    let clean_source = strip_windows_verbatim_prefix(&request.source_dir);
    let parallel_jobs = request.parallel_jobs.max(1);

    let emit_phase = |stage: BuildStage| {
        let _ = event_tx.send(BuildEvent::PhaseChanged(stage));
    };
    let emit_sys_log = |stage: BuildStage, text: String| {
        let batch = BuildLogBatch {
            chunks: vec![BuildLogChunk {
                stage,
                stream: BuildLogStream::System,
                text_lossy: text,
                timestamp_ms: current_unix_ms(),
            }],
            dropped_chunks: 0,
        };
        let _ = log_tx.try_send(batch);
    };

    emit_phase(BuildStage::Preflight);

    if let Some(tc) = request.frontend.gnu_toolchain()
        && let Some(ref missing_err) = tc.missing_pinned_profile_error
    {
        let headline = missing_err.clone();
        emit_sys_log(
            BuildStage::Preflight,
            pinara_core::tr!("engine.cmake.log_error", message = &headline),
        );
        return make_failure_outcome(
            &request,
            PathBuf::new(),
            parallel_jobs,
            false,
            BuildFailureKind::ConfigureFailed,
            headline,
            started_wall_ms,
            started_mono,
            String::new(),
            None,
            None,
            None,
            None,
            0,
        );
    }

    // Re-expand `preset` and `build_preset` against the active frontend environment BEFORE
    // computing `build_dir`, taking `lock_registry`, writing File API query, and spawning CMake (`P1-2`).
    let (fresh_preset, fresh_bp) = super::refresh_presets_for_managed_frontend(
        &clean_source,
        &request.frontend,
        &request.preset,
        request.build_preset.as_ref(),
    )
    .await;
    request.preset = fresh_preset;
    request.build_preset = fresh_bp;

    let fe_for_dir = request.frontend.clone();
    let preset_for_dir = request.preset.clone();
    let maybe_build_dir =
        tokio::task::spawn_blocking(move || fe_for_dir.effective_build_dir(&preset_for_dir))
            .await
            .ok()
            .flatten();

    let Some(build_dir) = maybe_build_dir else {
        let headline = pinara_core::tr!(
            "engine.cmake.preset_missing_binary_dir",
            name = request.preset.name
        );
        emit_sys_log(
            BuildStage::Preflight,
            pinara_core::tr!("engine.cmake.log_error", message = headline),
        );
        let outcome = make_failure_outcome(
            &request,
            PathBuf::new(),
            parallel_jobs,
            false,
            BuildFailureKind::ConfigureFailed,
            headline,
            started_wall_ms,
            started_mono,
            String::new(),
            None,
            None,
            None,
            None,
            0,
        );
        return outcome;
    };

    if !request.preset.is_selectable() {
        let headline = pinara_core::tr!(
            "engine.cmake.preset_not_selectable",
            name = request.preset.name,
            hidden = request.preset.hidden,
            condition = request.preset.condition_status.badge_label()
        );
        emit_sys_log(
            BuildStage::Preflight,
            pinara_core::tr!("engine.cmake.log_error", message = headline),
        );
        let outcome = make_failure_outcome(
            &request,
            build_dir,
            parallel_jobs,
            false,
            BuildFailureKind::ConfigureFailed,
            headline,
            started_wall_ms,
            started_mono,
            String::new(),
            None,
            None,
            None,
            None,
            0,
        );
        return outcome;
    }

    if cancel.is_cancelled() {
        let outcome = make_interrupted_outcome(
            &request,
            build_dir,
            parallel_jobs,
            false,
            BuildStatus::Cancelled {
                stage: BuildStage::Preflight,
            },
            started_wall_ms,
            started_mono,
            String::new(),
            None,
            None,
            None,
            0,
        );
        return outcome;
    }

    // 1. Acquire per-build-directory mutex
    let _dir_guard = match lock_registry.try_acquire(
        &build_dir,
        request.task_id,
        format!("{} ({})", request.action.label(), request.preset.name),
    ) {
        Ok(guard) => guard,
        Err(PinaraError::BuildDirBusy {
            active_task_id,
            active_operation,
            ..
        }) => {
            let headline = pinara_core::tr!(
                "engine.cmake.build_dir_busy",
                build_dir = build_dir.display(),
                task_id = active_task_id,
                operation = active_operation
            );
            emit_sys_log(
                BuildStage::Preflight,
                pinara_core::tr!("engine.cmake.log_mutex", message = headline),
            );
            let outcome = make_failure_outcome(
                &request,
                build_dir,
                parallel_jobs,
                false,
                BuildFailureKind::BuildDirBusy,
                headline,
                started_wall_ms,
                started_mono,
                String::new(),
                None,
                None,
                None,
                None,
                0,
            );
            return outcome;
        }
        Err(err) => {
            let headline = err.to_string();
            let outcome = make_failure_outcome(
                &request,
                build_dir,
                parallel_jobs,
                false,
                BuildFailureKind::ConfigureFailed,
                headline,
                started_wall_ms,
                started_mono,
                String::new(),
                None,
                None,
                None,
                None,
                0,
            );
            return outcome;
        }
    };

    // 2. Assess configure necessity & incompatible build directory
    if let Some(tc) = request.frontend.gnu_toolchain()
        && let Some(prof) = &tc.profile
        && request
            .preset
            .binary_dir
            .as_ref()
            .is_some_and(|orig| FilePathKey::from_path(orig) != FilePathKey::from_path(&build_dir))
    {
        emit_sys_log(
            BuildStage::Preflight,
            pinara_core::tr!(
                "engine.cmake.log_toolchain_isolated_dir",
                profile = prof.profile_id,
                build_dir = build_dir.display()
            ),
        );
    }

    let source_for_assess = clean_source.clone();
    let preset_for_assess = request.preset.clone();
    let dir_for_assess = build_dir.clone();
    let tc_for_assess = request.frontend.gnu_toolchain().cloned();
    let decision = tokio::task::spawn_blocking(move || {
        assess_configure_necessity_with_toolchain_sync(
            &source_for_assess,
            &preset_for_assess,
            Some(&dir_for_assess),
            tc_for_assess.as_ref(),
        )
    })
    .await
    .unwrap_or_else(|e| ConfigureDecision::NeedsConfigure {
        reason: pinara_core::tr!("engine.cmake.assess_task_failed", err = e),
    });

    if let ConfigureDecision::IncompatibleBuildDir { reason } = &decision {
        let headline = pinara_core::tr!(
            "engine.cmake.build_dir_incompatible_stopped",
            reason = reason
        );
        emit_sys_log(
            BuildStage::Preflight,
            pinara_core::tr!("engine.cmake.log_incompatible", message = headline),
        );
        let outcome = make_failure_outcome(
            &request,
            build_dir,
            parallel_jobs,
            false,
            BuildFailureKind::BuildDirIncompatible,
            headline,
            started_wall_ms,
            started_mono,
            String::new(),
            None,
            None,
            None,
            None,
            0,
        );
        return outcome;
    }

    let need_configure = request.action.forces_configure()
        || matches!(decision, ConfigureDecision::NeedsConfigure { .. });

    let mut total_dropped_chunks: u64 = 0;
    let mut configured_this_run = false;
    let mut configure_result: Option<ProcessResult> = None;
    let mut command_line_display = String::new();
    let mut file_api_snapshot: Option<CmakeFileApiSnapshot> = None;
    let mut toolchain_verification: Option<CmakeToolchainVerification> = None;

    // 3. Configure step (when forced or needed)
    if need_configure {
        if let ConfigureDecision::NeedsConfigure { reason } = &decision {
            emit_sys_log(
                BuildStage::Configure,
                pinara_core::tr!("engine.cmake.log_needs_configure", reason = reason),
            );
        } else {
            emit_sys_log(
                BuildStage::Configure,
                pinara_core::tr!(
                    "engine.cmake.log_requested_configure",
                    preset = request.preset.name
                ),
            );
        }

        emit_phase(BuildStage::Configure);

        if let Err(err) = write_file_api_query(&build_dir).await {
            let headline = pinara_core::tr!("engine.cmake.file_api_query_write_failed", err = err);
            emit_sys_log(
                BuildStage::Configure,
                pinara_core::tr!("engine.cmake.log_error", message = headline),
            );
            let outcome = make_failure_outcome(
                &request,
                build_dir,
                parallel_jobs,
                false,
                BuildFailureKind::ConfigureFailed,
                headline,
                started_wall_ms,
                started_mono,
                String::new(),
                None,
                None,
                None,
                None,
                total_dropped_chunks,
            );
            return outcome;
        }

        let cfg_args = request.frontend.configure_args(&request.preset, &build_dir);
        let cfg_cmd = request.frontend.display_command(&cfg_args);
        command_line_display = cfg_cmd.clone();
        emit_sys_log(
            BuildStage::Configure,
            pinara_core::tr!(
                "engine.cmake.log_start_configure",
                task_id = request.task_id.0,
                cmd = cfg_cmd,
                cwd = clean_source.display()
            ),
        );

        let mut proc_req = ProcessRequest::new(
            request.task_id,
            request.frontend.executable(),
            clean_source.clone(),
        )
        .args(cfg_args)
        .timeout(Some(request.configure_timeout));
        request.frontend.apply_environment(&mut proc_req);
        request.apply_extra_path_dirs(&mut proc_req);
        proc_req.workspace_id = request.workspace_id;
        proc_req.workspace_epoch = request.workspace_epoch;

        let (proc_res, dropped) = run_process_with_batched_logs(
            proc_req,
            BuildStage::Configure,
            request.log_batch_interval,
            cancel.clone(),
            log_tx.clone(),
            total_dropped_chunks,
        )
        .await;
        total_dropped_chunks = dropped;
        configured_this_run = true;

        if !proc_res.is_success() {
            let stdout_lossy = proc_res.stdout_lossy();
            let stderr_lossy = proc_res.stderr_lossy();
            let (kind, headline) = classify_build_failure(
                BuildStage::Configure,
                &proc_res.status,
                &stdout_lossy,
                &stderr_lossy,
            );
            emit_sys_log(
                BuildStage::Configure,
                pinara_core::tr!("engine.cmake.log_finished", message = headline),
            );
            let outcome = match proc_res.status {
                ProcessExitStatus::Cancelled => make_interrupted_outcome(
                    &request,
                    build_dir,
                    parallel_jobs,
                    configured_this_run,
                    BuildStatus::Cancelled {
                        stage: BuildStage::Configure,
                    },
                    started_wall_ms,
                    started_mono,
                    command_line_display,
                    None,
                    Some(proc_res),
                    None,
                    total_dropped_chunks,
                ),
                ProcessExitStatus::TimedOut => make_interrupted_outcome(
                    &request,
                    build_dir,
                    parallel_jobs,
                    configured_this_run,
                    BuildStatus::TimedOut {
                        stage: BuildStage::Configure,
                    },
                    started_wall_ms,
                    started_mono,
                    command_line_display,
                    None,
                    Some(proc_res),
                    None,
                    total_dropped_chunks,
                ),
                _ => make_failure_outcome(
                    &request,
                    build_dir,
                    parallel_jobs,
                    configured_this_run,
                    kind,
                    headline,
                    started_wall_ms,
                    started_mono,
                    command_line_display,
                    None,
                    Some(proc_res),
                    None,
                    None,
                    total_dropped_chunks,
                ),
            };
            return outcome;
        }

        configure_result = Some(proc_res);

        // 4. Read matching client-pinara File API reply after configure
        emit_phase(BuildStage::FileApi);
        match read_file_api_reply(&clean_source, &build_dir, Some(request.preset.name.clone()))
            .await
        {
            Ok(Some(snap)) => {
                emit_sys_log(
                    BuildStage::FileApi,
                    pinara_core::tr!(
                        "engine.cmake.log_file_api_parsed",
                        index = snap.index_file,
                        count = snap.executable_targets().len()
                    ),
                );
                if let Some(tc) = request.frontend.gnu_toolchain() {
                    let verif = snap.verify_gnu_toolchain_consistency(
                        tc.profile.as_ref(),
                        tc.ninja_executable.as_deref(),
                    );
                    let consistent = verif.is_fully_consistent();
                    let discrepancies = verif.discrepancy_messages();
                    toolchain_verification = Some(verif);
                    if consistent {
                        if let Some(prof) = &tc.profile {
                            emit_sys_log(
                                BuildStage::FileApi,
                                pinara_core::tr!(
                                    "engine.cmake.log_toolchain_verified",
                                    profile = prof.profile_id
                                ),
                            );
                        }
                    } else {
                        for msg in &discrepancies {
                            emit_sys_log(
                                BuildStage::FileApi,
                                pinara_core::tr!(
                                    "engine.cmake.log_toolchain_discrepancy",
                                    detail = msg
                                ),
                            );
                        }
                        let headline = pinara_core::tr!(
                            "engine.cmake.toolchain_lock_unsatisfied_stopped",
                            details = discrepancies.join("; ")
                        );
                        emit_sys_log(
                            BuildStage::FileApi,
                            pinara_core::tr!("engine.cmake.log_error", message = &headline),
                        );
                        let _ = event_tx.send(BuildEvent::FileApiUpdated(Box::new(snap.clone())));
                        let mut outcome = make_failure_outcome(
                            &request,
                            build_dir,
                            parallel_jobs,
                            configured_this_run,
                            BuildFailureKind::ConfigureFailed,
                            headline,
                            started_wall_ms,
                            started_mono,
                            command_line_display,
                            Some(snap),
                            configure_result,
                            None,
                            None,
                            total_dropped_chunks,
                        );
                        outcome.toolchain_verification = toolchain_verification;
                        return outcome;
                    }
                }
                let _ = event_tx.send(BuildEvent::FileApiUpdated(Box::new(snap.clone())));
                file_api_snapshot = Some(snap);
            }
            Ok(None) => {
                let headline = pinara_core::tr!(
                    "engine.cmake.configure_ok_missing_matching_reply",
                    build_dir = build_dir.display()
                );
                emit_sys_log(
                    BuildStage::FileApi,
                    pinara_core::tr!("engine.cmake.log_error", message = headline),
                );
                let outcome = make_failure_outcome(
                    &request,
                    build_dir,
                    parallel_jobs,
                    configured_this_run,
                    BuildFailureKind::ConfigureFailed,
                    headline,
                    started_wall_ms,
                    started_mono,
                    command_line_display,
                    None,
                    configure_result,
                    None,
                    None,
                    total_dropped_chunks,
                );
                return outcome;
            }
            Err(err) => {
                let headline = pinara_core::tr!("engine.cmake.file_api_parse_failed", err = err);
                emit_sys_log(
                    BuildStage::FileApi,
                    pinara_core::tr!("engine.cmake.log_error", message = headline),
                );
                let outcome = make_failure_outcome(
                    &request,
                    build_dir,
                    parallel_jobs,
                    configured_this_run,
                    BuildFailureKind::ConfigureFailed,
                    headline,
                    started_wall_ms,
                    started_mono,
                    command_line_display,
                    None,
                    configure_result,
                    None,
                    None,
                    total_dropped_chunks,
                );
                return outcome;
            }
        }

        if !request.action.runs_build_step() {
            emit_phase(BuildStage::Completed);
            let finished_wall_ms = current_unix_ms();
            let resolved_target = file_api_snapshot
                .as_ref()
                .and_then(|s| s.resolve_selected_target(request.target_name.as_deref()))
                .map(|t| t.name.clone())
                .or_else(|| request.target_name.clone());
            let target_identity = Some(match &request.frontend {
                super::BuildFrontend::EspIdf(_) => BuildTargetIdentity::for_esp_idf(
                    &request.preset.name,
                    resolved_target.as_deref(),
                ),
                super::BuildFrontend::Cmake(_) | super::BuildFrontend::CmakeManaged { .. } => {
                    BuildTargetIdentity::for_cmake(&request.preset.name, resolved_target.as_deref())
                }
            });
            let summary = BuildRunSummary {
                task_id: request.task_id,
                workspace_id: request.workspace_id,
                workspace_epoch: request.workspace_epoch,
                action: request.action,
                target_identity,
                preset_name: request.preset.name.clone(),
                target_name: resolved_target,
                build_dir,
                parallel_jobs,
                configured_this_run,
                status: BuildStatus::Succeeded,
                started_at_ms: started_wall_ms,
                finished_at_ms: finished_wall_ms,
                duration_ms: started_mono.elapsed().as_millis() as u64,
                command_line_display,
                exit_code: Some(0),
                verified_elf: None,
                artifact: None,
                source_modified_during_build: false,
                stdout_truncated: configure_result
                    .as_ref()
                    .is_some_and(|r| r.stdout_truncated),
                stderr_truncated: configure_result
                    .as_ref()
                    .is_some_and(|r| r.stderr_truncated),
                job_cleanup_error: configure_result
                    .as_ref()
                    .and_then(|r| r.job_cleanup_error.clone()),
            };
            return BuildRunOutcome {
                summary,
                file_api: file_api_snapshot,
                toolchain_verification,
                configure_result,
                build_result: None,
                diagnostics: DiagnosticCollection::default(),
                linker_overflows: Vec::new(),
                dropped_log_chunks: total_dropped_chunks,
            };
        }
    } else {
        emit_sys_log(
            BuildStage::Preflight,
            pinara_core::tr!(
                "engine.cmake.log_skip_configure_up_to_date",
                build_dir = build_dir.display()
            ),
        );
        if let Ok(Some(snap)) =
            read_file_api_reply(&clean_source, &build_dir, Some(request.preset.name.clone())).await
        {
            if let Some(tc) = request.frontend.gnu_toolchain() {
                let verif = snap.verify_gnu_toolchain_consistency(
                    tc.profile.as_ref(),
                    tc.ninja_executable.as_deref(),
                );
                let consistent = verif.is_fully_consistent();
                let discrepancies = verif.discrepancy_messages();
                toolchain_verification = Some(verif);
                if !consistent {
                    for msg in &discrepancies {
                        emit_sys_log(
                            BuildStage::Preflight,
                            pinara_core::tr!(
                                "engine.cmake.log_toolchain_discrepancy",
                                detail = msg
                            ),
                        );
                    }
                    let headline = pinara_core::tr!(
                        "engine.cmake.toolchain_lock_unsatisfied_stopped",
                        details = discrepancies.join("; ")
                    );
                    emit_sys_log(
                        BuildStage::Preflight,
                        pinara_core::tr!("engine.cmake.log_error", message = &headline),
                    );
                    let _ = event_tx.send(BuildEvent::FileApiUpdated(Box::new(snap.clone())));
                    let mut outcome = make_failure_outcome(
                        &request,
                        build_dir,
                        parallel_jobs,
                        configured_this_run,
                        BuildFailureKind::ConfigureFailed,
                        headline,
                        started_wall_ms,
                        started_mono,
                        command_line_display,
                        Some(snap),
                        configure_result,
                        None,
                        None,
                        total_dropped_chunks,
                    );
                    outcome.toolchain_verification = toolchain_verification;
                    return outcome;
                }
            }
            let _ = event_tx.send(BuildEvent::FileApiUpdated(Box::new(snap.clone())));
            file_api_snapshot = Some(snap);
        }
    }

    if cancel.is_cancelled() {
        let outcome = make_interrupted_outcome(
            &request,
            build_dir,
            parallel_jobs,
            configured_this_run,
            BuildStatus::Cancelled {
                stage: BuildStage::Build,
            },
            started_wall_ms,
            started_mono,
            command_line_display,
            file_api_snapshot,
            configure_result,
            None,
            total_dropped_chunks,
        );
        return outcome;
    }

    // 5. Resolve the target in the same configuration that CMake will build.
    let configuration = file_api_snapshot.as_ref().and_then(|snapshot| {
        build_configuration(&request.preset, request.build_preset.as_ref(), snapshot)
    });
    let resolved_target_model = file_api_snapshot.as_ref().and_then(|snap| {
        snap.resolve_selected_target_in_configuration(request.target_name.as_deref(), configuration)
            .cloned()
    });

    if (request.target_name.is_some() || configuration.is_some())
        && file_api_snapshot.is_some()
        && resolved_target_model.is_none()
    {
        let requested = request
            .target_name
            .as_deref()
            .unwrap_or_else(|| pinara_core::tr!("engine.cmake.default_executable_target"));
        let headline = pinara_core::tr!(
            "engine.cmake.selected_target_missing",
            target = requested,
            preset = request.preset.name,
            config = configuration
                .unwrap_or_else(|| pinara_core::tr!("engine.cmake.single_configuration"))
        );
        emit_sys_log(
            BuildStage::Preflight,
            pinara_core::tr!("engine.cmake.log_error", message = headline),
        );
        let outcome = make_failure_outcome(
            &request,
            build_dir,
            parallel_jobs,
            configured_this_run,
            BuildFailureKind::ConfigureFailed,
            headline,
            started_wall_ms,
            started_mono,
            command_line_display,
            file_api_snapshot,
            configure_result,
            None,
            None,
            total_dropped_chunks,
        );
        return outcome;
    }

    let target_id = resolved_target_model.as_ref().map(|t| t.id.clone());
    let effective_target_name = resolved_target_model
        .as_ref()
        .map(|t| t.name.clone())
        .or_else(|| request.target_name.clone());

    let expected_artifact_path = resolved_target_model
        .as_ref()
        .and_then(|t| t.primary_artifact.as_ref())
        .map(|a| (a.full_path.clone(), a.is_elf_candidate));

    let pre_build_mtime: Option<SystemTime> = match expected_artifact_path.as_ref() {
        Some((p, _)) => tokio::fs::metadata(p)
            .await
            .ok()
            .and_then(|m| m.modified().ok()),
        None => None,
    };
    let build_phase_deadline = Instant::now().checked_add(request.build_timeout);
    let pre_build_flash_img = inspect_pre_build_flash_image(
        request.flash_config.as_ref(),
        &clean_source,
        &build_dir,
        cancel.clone(),
        build_phase_deadline,
    )
    .await;

    // 6. Run `cmake --build`
    emit_phase(BuildStage::Build);
    let build_args = match &request.frontend {
        super::BuildFrontend::EspIdf(idf) => {
            let actions: &[&str] = if request.action.clean_first() {
                &["clean", "build"]
            } else {
                &["build"]
            };
            idf.args(&build_dir, actions)
        }
        super::BuildFrontend::Cmake(_) | super::BuildFrontend::CmakeManaged { .. } => {
            build_cmake_build_args(
                &request.preset,
                request.build_preset.as_ref(),
                &build_dir,
                effective_target_name.as_deref(),
                parallel_jobs,
                request.action.clean_first(),
                configuration,
            )
        }
    };
    let build_cmd_display = request.frontend.display_command(&build_args);
    command_line_display = build_cmd_display.clone();

    emit_sys_log(
        BuildStage::Build,
        pinara_core::tr!(
            "engine.cmake.log_start_build",
            task_id = request.task_id.0,
            cmd = build_cmd_display
        ),
    );

    let mut build_proc_req = ProcessRequest::new(
        request.task_id,
        request.frontend.executable(),
        clean_source.clone(),
    )
    .args(build_args)
    .timeout(Some(request.build_timeout));
    let uses_isolated_build_dir = request
        .preset
        .binary_dir
        .as_ref()
        .is_none_or(|orig| FilePathKey::from_path(orig) != FilePathKey::from_path(&build_dir));
    if uses_isolated_build_dir
        && let Some(bp) = matching_build_preset(&request.preset, request.build_preset.as_ref())
    {
        match &request.frontend {
            super::BuildFrontend::CmakeManaged { toolchain, .. } => {
                toolchain.apply_with_preset_environment(&mut build_proc_req, &bp.environment);
            }
            super::BuildFrontend::Cmake(_) => {
                super::apply_preset_env_entries_to_request(&mut build_proc_req, &bp.environment);
            }
            super::BuildFrontend::EspIdf(_) => {
                request.frontend.apply_environment(&mut build_proc_req);
            }
        }
    } else {
        request.frontend.apply_environment(&mut build_proc_req);
    }
    request.apply_extra_path_dirs(&mut build_proc_req);
    build_proc_req.workspace_id = request.workspace_id;
    build_proc_req.workspace_epoch = request.workspace_epoch;

    let (build_res, build_dropped) = run_process_with_batched_logs(
        build_proc_req,
        BuildStage::Build,
        request.log_batch_interval,
        cancel.clone(),
        log_tx.clone(),
        total_dropped_chunks,
    )
    .await;
    total_dropped_chunks = build_dropped;

    if !build_res.is_success() {
        let stdout_lossy = build_res.stdout_lossy();
        let stderr_lossy = build_res.stderr_lossy();
        let (kind, headline) = classify_build_failure(
            BuildStage::Build,
            &build_res.status,
            &stdout_lossy,
            &stderr_lossy,
        );
        emit_sys_log(
            BuildStage::Build,
            pinara_core::tr!("engine.cmake.log_finished", message = headline),
        );

        let outcome = match build_res.status {
            ProcessExitStatus::Cancelled => make_interrupted_outcome(
                &request,
                build_dir,
                parallel_jobs,
                configured_this_run,
                BuildStatus::Cancelled {
                    stage: BuildStage::Build,
                },
                started_wall_ms,
                started_mono,
                command_line_display,
                file_api_snapshot,
                configure_result,
                Some(build_res),
                total_dropped_chunks,
            ),
            ProcessExitStatus::TimedOut => make_interrupted_outcome(
                &request,
                build_dir,
                parallel_jobs,
                configured_this_run,
                BuildStatus::TimedOut {
                    stage: BuildStage::Build,
                },
                started_wall_ms,
                started_mono,
                command_line_display,
                file_api_snapshot,
                configure_result,
                Some(build_res),
                total_dropped_chunks,
            ),
            _ => make_failure_outcome(
                &request,
                build_dir,
                parallel_jobs,
                configured_this_run,
                kind,
                headline,
                started_wall_ms,
                started_mono,
                command_line_display,
                file_api_snapshot,
                configure_result,
                Some(build_res),
                effective_target_name,
                total_dropped_chunks,
            ),
        };
        return outcome;
    }

    // 7. Verify produced ELF artifact exists, is readable, and has a valid ELF header
    // (Incremental builds where ELF mtime did not change remain valid successes!)
    emit_phase(BuildStage::VerifyOutput);
    if cancel.is_cancelled() {
        return make_interrupted_outcome(
            &request,
            build_dir,
            parallel_jobs,
            configured_this_run,
            BuildStatus::Cancelled {
                stage: BuildStage::VerifyOutput,
            },
            started_wall_ms,
            started_mono,
            command_line_display,
            file_api_snapshot,
            configure_result,
            Some(build_res),
            total_dropped_chunks,
        );
    }
    if build_phase_deadline.is_some_and(|dl| Instant::now() >= dl) {
        return make_interrupted_outcome(
            &request,
            build_dir,
            parallel_jobs,
            configured_this_run,
            BuildStatus::TimedOut {
                stage: BuildStage::VerifyOutput,
            },
            started_wall_ms,
            started_mono,
            command_line_display,
            file_api_snapshot,
            configure_result,
            Some(build_res),
            total_dropped_chunks,
        );
    }
    let verified_elf = if let Some((artifact_path, is_elf_candidate)) = expected_artifact_path {
        let path_for_check = artifact_path.clone();
        let verify_res = tokio::task::spawn_blocking(move || {
            verify_artifact_file_sync(&path_for_check, is_elf_candidate, pre_build_mtime)
        })
        .await;

        match verify_res {
            Ok(Ok(info)) => {
                if let Some(elf) = &info {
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
                            machine = elf.machine_name,
                            note = mtime_note
                        ),
                    );
                }
                info
            }
            Ok(Err(err_msg)) => {
                emit_sys_log(
                    BuildStage::VerifyOutput,
                    pinara_core::tr!("engine.cmake.log_error", message = err_msg),
                );
                let outcome = make_failure_outcome(
                    &request,
                    build_dir,
                    parallel_jobs,
                    configured_this_run,
                    BuildFailureKind::ArtifactVerificationFailed,
                    err_msg,
                    started_wall_ms,
                    started_mono,
                    command_line_display,
                    file_api_snapshot,
                    configure_result,
                    Some(build_res),
                    effective_target_name,
                    total_dropped_chunks,
                );
                return outcome;
            }
            Err(join_err) => {
                let err_msg =
                    pinara_core::tr!("engine.cmake.elf_verify_task_failed", err = join_err);
                let outcome = make_failure_outcome(
                    &request,
                    build_dir,
                    parallel_jobs,
                    configured_this_run,
                    BuildFailureKind::ArtifactVerificationFailed,
                    err_msg,
                    started_wall_ms,
                    started_mono,
                    command_line_display,
                    file_api_snapshot,
                    configure_result,
                    Some(build_res),
                    effective_target_name,
                    total_dropped_chunks,
                );
                return outcome;
            }
        }
    } else {
        None
    };

    let finished_wall_ms = current_unix_ms();

    let cmake_target_identity = match &request.frontend {
        super::BuildFrontend::EspIdf(_) => {
            BuildTargetIdentity::for_esp_idf(&request.preset.name, effective_target_name.as_deref())
        }
        super::BuildFrontend::Cmake(_) | super::BuildFrontend::CmakeManaged { .. } => {
            BuildTargetIdentity::for_cmake(&request.preset.name, effective_target_name.as_deref())
        }
    };

    // 8. Snapshot the verified ELF and write its BuildArtifact record (B-03 / A2-01 / D2-02).
    // A snapshot or bound flash-image failure fails the run so `last_successful_build` keeps the previous good artifact.
    let mut artifact = None;
    if let (Some(store), Some(elf)) = (request.artifact_store.clone(), verified_elf.as_ref()) {
        let elf_relinked_this_run = elf.mtime_changed == Some(true);
        let cancel_for_img = cancel.clone();
        let flash_image_input = match tokio::task::spawn_blocking(move || {
            resolve_post_build_flash_image(
                pre_build_flash_img?,
                elf_relinked_this_run,
                &cancel_for_img,
                build_phase_deadline,
            )
        })
        .await
        .map_err(|err| PinaraError::InvalidState(err.to_string()))
        .and_then(|r| r)
        {
            Ok(img) => img,
            Err(err) => {
                if let Some(status) = verification_interruption(&err) {
                    return make_interrupted_outcome(
                        &request,
                        build_dir,
                        parallel_jobs,
                        configured_this_run,
                        status,
                        started_wall_ms,
                        started_mono,
                        command_line_display,
                        file_api_snapshot,
                        configure_result,
                        Some(build_res),
                        total_dropped_chunks,
                    );
                }
                let err_msg = match err {
                    PinaraError::InvalidState(msg) => msg,
                    other => other.to_string(),
                };
                emit_sys_log(
                    BuildStage::VerifyOutput,
                    pinara_core::tr!("engine.cmake.log_error", message = err_msg),
                );
                return make_failure_outcome(
                    &request,
                    build_dir,
                    parallel_jobs,
                    configured_this_run,
                    BuildFailureKind::ArtifactVerificationFailed,
                    err_msg,
                    started_wall_ms,
                    started_mono,
                    command_line_display,
                    file_api_snapshot,
                    configure_result,
                    Some(build_res),
                    effective_target_name,
                    total_dropped_chunks,
                );
            }
        };

        let mut build_text = build_res.stdout_lossy();
        build_text.push_str(&build_res.stderr_lossy());
        let effective_config_hint = configuration
            .map(str::to_owned)
            .or_else(|| request.preset.build_type().map(str::to_owned));
        let input = ArtifactCaptureInput {
            artifact_id: format!("art-{finished_wall_ms}-{}", request.task_id.0),
            workspace_root: strip_windows_verbatim_prefix(&request.source_dir),
            target_identity: Some(cmake_target_identity.clone()),
            target_id,
            target_name: effective_target_name.clone(),
            configure_preset: request.preset.name.clone(),
            build_configuration: effective_config_hint.clone(),
            toolchain_fingerprint: String::new(),
            configuration_digest: String::new(),
            build_directory: build_dir.clone(),
            original_elf_path: elf.path.clone(),
            build_started_at_ms: started_wall_ms,
            build_finished_at_ms: finished_wall_ms,
            source_state: SourceStateSummary {
                configured_this_run,
                modified_during_build: false,
            },
            diagnostics: DiagnosticsSummary::from_output(&build_text),
            memory_layout: request.memory_layout.clone(),
            raw_build_output: Some(build_text),
            flash_image: flash_image_input,
        };
        let cache_path = build_dir.join("CMakeCache.txt");
        let cancel_for_capture = cancel.clone();
        let captured = tokio::task::spawn_blocking(move || {
            let mut input = input;
            let (tc_fp, cfg_digest, resolved_cfg) = cache_fingerprints_sync(
                &cache_path,
                &input.configure_preset,
                effective_config_hint.as_deref(),
                &cancel_for_capture,
                build_phase_deadline,
            )?;
            input.toolchain_fingerprint = tc_fp;
            input.configuration_digest = cfg_digest;
            if input.build_configuration.is_none() {
                input.build_configuration = resolved_cfg;
            }
            store.capture_with_budget_sync(input, &cancel_for_capture, build_phase_deadline)
        })
        .await
        .map_err(|err| PinaraError::InvalidState(err.to_string()))
        .and_then(|r| r);
        match captured {
            Ok(a) => {
                let warning = match a.debug_unavailable_reason() {
                    None => "",
                    Some(DebugUnavailableReason::SplitDebugReference) => {
                        pinara_core::tr!("engine.cmake.snapshot_warn_split_dwarf")
                    }
                    Some(DebugUnavailableReason::MissingDebugLine) => {
                        pinara_core::tr!("engine.cmake.snapshot_warn_no_debug_line")
                    }
                    Some(DebugUnavailableReason::UnsupportedCompressedDebug) => {
                        pinara_core::tr!("engine.cmake.snapshot_warn_unsupported_compressed_dwarf")
                    }
                    Some(_) => pinara_core::tr!("engine.cmake.snapshot_warn_no_dwarf"),
                };
                emit_sys_log(
                    BuildStage::VerifyOutput,
                    pinara_core::tr!(
                        "engine.cmake.log_snapshot_created",
                        sha256 = a.elf_sha256,
                        path = a.snapshot_elf_path.display(),
                        warning = warning
                    ),
                );
                if let Some(bound) = &a.program_image {
                    emit_sys_log(
                        BuildStage::VerifyOutput,
                        pinara_core::tr!(
                            "engine.cmake.log_bound_flash_image",
                            format = bound.format.short_label(),
                            bytes = bound.image_byte_len,
                            sha256 = &bound.image_sha256[..12.min(bound.image_sha256.len())],
                            path = bound.snapshot_image_path.display()
                        ),
                    );
                }
                if let Some(mem) = &a.memory_usage {
                    let format_region_log =
                        |used: u64,
                         cap_opt: Option<u64>,
                         pct_opt: Option<f64>,
                         ov_opt: Option<u64>| {
                            let mut s = match (cap_opt, pct_opt) {
                                (Some(cap), Some(pct)) => format!(
                                    "{} / {} ({pct:.1}%)",
                                    format_memory_bytes(used),
                                    format_memory_bytes(cap)
                                ),
                                (Some(cap), None) => format!(
                                    "{} / {}",
                                    format_memory_bytes(used),
                                    format_memory_bytes(cap)
                                ),
                                (None, _) => format!("{} ({used} B)", format_memory_bytes(used)),
                            };
                            if let Some(ov) = ov_opt.filter(|&b| b > 0) {
                                s.push_str(&format!(" [+{}]", format_memory_bytes(ov)));
                            }
                            s
                        };
                    let flash_str = format_region_log(
                        mem.flash_used_bytes,
                        mem.flash_capacity_bytes,
                        mem.flash_percent(),
                        mem.flash_overflow_bytes,
                    );
                    let ram_str = format_region_log(
                        mem.ram_used_bytes,
                        mem.ram_capacity_bytes,
                        mem.ram_percent(),
                        mem.ram_overflow_bytes,
                    );
                    let delta_note = mem
                        .delta
                        .as_ref()
                        .map(|d| {
                            format!(
                                " [Δ Flash {}, RAM {}]",
                                format_memory_delta(d.flash_delta_bytes),
                                format_memory_delta(d.ram_delta_bytes)
                            )
                        })
                        .unwrap_or_default();
                    emit_sys_log(
                        BuildStage::VerifyOutput,
                        pinara_core::tr!(
                            "engine.cmake.log_memory_usage_summary",
                            flash = flash_str,
                            ram = ram_str,
                            delta = delta_note
                        ),
                    );
                }
                artifact = Some(a);
            }
            Err(err) => {
                if let Some(status) = verification_interruption(&err) {
                    return make_interrupted_outcome(
                        &request,
                        build_dir,
                        parallel_jobs,
                        configured_this_run,
                        status,
                        started_wall_ms,
                        started_mono,
                        command_line_display,
                        file_api_snapshot,
                        configure_result,
                        Some(build_res),
                        total_dropped_chunks,
                    );
                }
                let err_msg = pinara_core::tr!("engine.cmake.snapshot_failed", err = err);
                emit_sys_log(
                    BuildStage::VerifyOutput,
                    pinara_core::tr!("engine.cmake.log_error", message = err_msg),
                );
                let outcome = make_failure_outcome(
                    &request,
                    build_dir,
                    parallel_jobs,
                    configured_this_run,
                    BuildFailureKind::ArtifactSnapshotFailed,
                    err_msg,
                    started_wall_ms,
                    started_mono,
                    command_line_display,
                    file_api_snapshot,
                    configure_result,
                    Some(build_res),
                    effective_target_name,
                    total_dropped_chunks,
                );
                return outcome;
            }
        }
    }

    emit_phase(BuildStage::Completed);
    let duration_ms = started_mono.elapsed().as_millis() as u64;
    emit_sys_log(
        BuildStage::Completed,
        pinara_core::tr!(
            "engine.cmake.log_build_completed",
            action = request.action.label(),
            preset = request.preset.name,
            target = effective_target_name
                .as_deref()
                .unwrap_or_else(|| pinara_core::tr!("engine.cmake.default_target_short")),
            duration_ms = duration_ms
        ),
    );

    let summary = BuildRunSummary {
        task_id: request.task_id,
        workspace_id: request.workspace_id,
        workspace_epoch: request.workspace_epoch,
        action: request.action,
        target_identity: Some(cmake_target_identity),
        preset_name: request.preset.name.clone(),
        target_name: effective_target_name,
        build_dir,
        parallel_jobs,
        configured_this_run,
        status: BuildStatus::Succeeded,
        started_at_ms: started_wall_ms,
        finished_at_ms: finished_wall_ms,
        duration_ms,
        command_line_display,
        exit_code: Some(0),
        verified_elf,
        artifact,
        source_modified_during_build: false,
        stdout_truncated: configure_result
            .as_ref()
            .is_some_and(|r| r.stdout_truncated)
            || build_res.stdout_truncated,
        stderr_truncated: configure_result
            .as_ref()
            .is_some_and(|r| r.stderr_truncated)
            || build_res.stderr_truncated,
        job_cleanup_error: build_res.job_cleanup_error.clone().or_else(|| {
            configure_result
                .as_ref()
                .and_then(|r| r.job_cleanup_error.clone())
        }),
    };

    BuildRunOutcome {
        summary,
        file_api: file_api_snapshot,
        toolchain_verification,
        configure_result,
        build_result: Some(build_res),
        diagnostics: DiagnosticCollection::default(),
        linker_overflows: Vec::new(),
        dropped_log_chunks: total_dropped_chunks,
    }
}

#[derive(Clone)]
struct PreBuildFlashImageStamp {
    existed: bool,
    modified: Option<SystemTime>,
    sha256: Option<String>,
}

pub(crate) struct PreBuildFlashImageCheck {
    candidates: Vec<(PathBuf, PreBuildFlashImageStamp)>,
    explicit_format: Option<FlashImageFormat>,
    base_address: Option<u64>,
}

pub(crate) async fn inspect_pre_build_flash_image(
    flash_cfg: Option<&ProjectFlashConfig>,
    source_dir: &Path,
    build_dir: &Path,
    cancel: CancelToken,
    deadline: Option<Instant>,
) -> Result<Option<PreBuildFlashImageCheck>, PinaraError> {
    let Some(cfg) = flash_cfg else {
        return Ok(None);
    };
    let Some(raw) = cfg
        .image_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    else {
        return Ok(None);
    };
    let p = Path::new(raw);
    let paths = if p.is_absolute() {
        vec![strip_windows_verbatim_prefix(p)]
    } else {
        vec![build_dir.join(p), source_dir.join(p)]
    };
    let explicit_format = cfg.image_format;
    let base_address = cfg.image_base_address;
    tokio::task::spawn_blocking(move || {
        let mut candidates = Vec::with_capacity(paths.len());
        for cand in paths {
            let meta = match std::fs::metadata(&cand) {
                Ok(meta) => Some(meta),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(source) => return Err(PinaraError::FileIo { path: cand, source }),
            };
            let existed = meta.as_ref().is_some_and(|m| m.is_file());
            let modified = meta.and_then(|m| m.modified().ok());
            let sha256 = if existed {
                let bytes = crate::persistence::read_file_bounded_sync(
                    &cand,
                    crate::persistence::MAX_FLASH_IMAGE_BYTES,
                    Some(&cancel),
                    deadline,
                )?;
                Some(sha256_hex(&bytes))
            } else {
                None
            };
            candidates.push((
                cand,
                PreBuildFlashImageStamp {
                    existed,
                    modified,
                    sha256,
                },
            ));
        }
        Ok(Some(PreBuildFlashImageCheck {
            candidates,
            explicit_format,
            base_address,
        }))
    })
    .await
    .map_err(|err| PinaraError::InvalidState(err.to_string()))?
}

pub(crate) fn resolve_post_build_flash_image(
    pre_state: Option<PreBuildFlashImageCheck>,
    elf_relinked_this_run: bool,
    cancel: &CancelToken,
    deadline: Option<Instant>,
) -> Result<Option<FlashImageCaptureInput>, PinaraError> {
    let Some(pre_state) = pre_state else {
        return Ok(None);
    };
    let found = pre_state.candidates.iter().find(|(p, _)| p.is_file());
    let Some((path, pre_stamp)) = found else {
        let display = pre_state
            .candidates
            .first()
            .map(|(p, _)| p.display().to_string())
            .unwrap_or_default();
        return Err(PinaraError::InvalidState(pinara_core::tr!(
            "engine.cmake.bound_flash_image_missing",
            path = display
        )));
    };
    let post_mtime = std::fs::metadata(path).ok().and_then(|m| m.modified().ok());
    let post_bytes = crate::persistence::read_file_bounded_sync(
        path,
        crate::persistence::MAX_FLASH_IMAGE_BYTES,
        Some(cancel),
        deadline,
    )?;
    let post_sha = sha256_hex(&post_bytes);
    let updated_this_run = if !pre_stamp.existed {
        true
    } else {
        let mtime_advanced =
            matches!((pre_stamp.modified, post_mtime), (Some(pre), Some(post)) if post > pre);
        let content_changed = pre_stamp.sha256.as_deref() != Some(post_sha.as_str());
        mtime_advanced || content_changed
    };
    if elf_relinked_this_run && !updated_this_run {
        return Err(PinaraError::InvalidState(pinara_core::tr!(
            "engine.cmake.bound_flash_image_stale",
            path = path.display()
        )));
    }
    let format = pre_state
        .explicit_format
        .or_else(|| FlashImageFormat::infer_from_path(path))
        .ok_or_else(|| {
            PinaraError::InvalidState(pinara_core::tr!(
                "core.project.err_flash_image_format_unknown",
                path = path.display()
            ))
        })?;
    if format == FlashImageFormat::RawBin && pre_state.base_address.is_none() {
        return Err(PinaraError::InvalidState(
            pinara_core::tr!("core.flash.err_raw_bin_missing_base_addr").to_string(),
        ));
    }
    Ok(Some(FlashImageCaptureInput {
        original_image_path: path.clone(),
        format,
        base_address: pre_state.base_address,
        updated_this_run,
    }))
}

/// Runs a `ProcessRequest` and coalesces its stdout/stderr chunks at `batch_interval` (~20 Hz)
/// into `log_tx` without ever blocking pipe draining.
pub(crate) async fn run_process_with_batched_logs(
    proc_req: ProcessRequest,
    stage: BuildStage,
    batch_interval: Duration,
    cancel: CancelToken,
    log_tx: mpsc::Sender<BuildLogBatch>,
    dropped_before: u64,
) -> (ProcessResult, u64) {
    use std::sync::atomic::{AtomicU64, Ordering};
    let (raw_tx, mut raw_rx) = mpsc::channel::<ProcessOutputChunk>(256);
    let dropped = Arc::new(AtomicU64::new(dropped_before));
    let batch_dropped = dropped.clone();
    let interval = batch_interval.max(Duration::from_millis(10));
    let batcher_handle = tokio::spawn(async move {
        let mut pending = Vec::with_capacity(DEFAULT_LOG_BATCH_MAX_CHUNKS);
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            tokio::select! {
                maybe_chunk = raw_rx.recv() => {
                    let Some(chunk) = maybe_chunk else { break };
                    pending.push(BuildLogChunk {
                        stage,
                        stream: BuildLogStream::from(chunk.stream),
                        text_lossy: chunk.text_lossy,
                        timestamp_ms: current_unix_ms(),
                    });
                    if pending.len() >= DEFAULT_LOG_BATCH_MAX_CHUNKS {
                        flush_batch(&log_tx, &mut pending, &batch_dropped);
                    }
                }
                _ = ticker.tick() => {
                    if !pending.is_empty() {
                        flush_batch(&log_tx, &mut pending, &batch_dropped);
                    }
                }
            }
        }
        flush_batch(&log_tx, &mut pending, &batch_dropped);
    });
    let result = ProcessRunner::new()
        .run_with_output_counter(proc_req, cancel, Some(raw_tx), None, dropped.clone())
        .await;
    batcher_handle.await.expect("build log batcher panicked");
    (result, dropped.load(Ordering::Relaxed))
}

fn flush_batch(
    log_tx: &mpsc::Sender<BuildLogBatch>,
    pending: &mut Vec<BuildLogChunk>,
    dropped: &std::sync::atomic::AtomicU64,
) {
    use std::sync::atomic::Ordering;
    let count = pending.len() as u64;
    let batch = BuildLogBatch {
        chunks: std::mem::take(pending),
        dropped_chunks: dropped.load(Ordering::Relaxed),
    };
    if log_tx.try_send(batch).is_err() {
        dropped.fetch_add(count, Ordering::Relaxed);
    }
}

fn verify_artifact_file_sync(
    path: &Path,
    is_elf_candidate: bool,
    pre_build_mtime: Option<SystemTime>,
) -> Result<Option<ElfFormatSummary>, String> {
    let meta = std::fs::metadata(path).map_err(|err| {
        pinara_core::tr!(
            "engine.cmake.verify_elf_missing",
            path = path.display(),
            err = err
        )
    })?;
    if !meta.is_file() {
        return Err(pinara_core::tr!(
            "engine.cmake.verify_elf_not_file",
            path = path.display()
        ));
    }
    let byte_len = meta.len();
    if byte_len == 0 {
        return Err(pinara_core::tr!(
            "engine.cmake.verify_elf_empty",
            path = path.display()
        ));
    }

    let post_mtime = meta.modified().ok();
    let mtime_changed = match (pre_build_mtime, post_mtime) {
        (Some(before), Some(after)) => Some(after != before),
        (None, Some(_)) => Some(true),
        _ => None,
    };

    let mut header = [0u8; 64];
    let read_len = {
        use std::io::Read as _;
        let mut f = std::fs::File::open(path).map_err(|err| {
            pinara_core::tr!(
                "engine.cmake.verify_elf_open_failed",
                path = path.display(),
                err = err
            )
        })?;
        f.read(&mut header).map_err(|err| {
            pinara_core::tr!(
                "engine.cmake.verify_elf_read_header_failed",
                path = path.display(),
                err = err
            )
        })?
    };

    if let Some(info) = parse_elf_header_bytes(&header[..read_len]) {
        Ok(Some(ElfFormatSummary {
            path: strip_windows_verbatim_prefix(path),
            byte_len,
            is_64bit: info.is_64bit,
            little_endian: info.little_endian,
            machine: info.machine,
            machine_name: info.machine_name,
            mtime_changed,
        }))
    } else if is_elf_candidate {
        Err(pinara_core::tr!(
            "engine.cmake.verify_elf_invalid_magic",
            path = path.display(),
            bytes = read_len
        ))
    } else {
        Ok(None)
    }
}

const MAX_CMAKE_CACHE_BYTES: u64 = 8 * 1024 * 1024;

/// `(toolchain_fingerprint, configuration_digest, resolved_build_configuration)` from `CMakeCache.txt`:
/// the toolchain hash covers compiler/toolchain/generator entries, and the configuration hash covers
/// sorted cache entries plus preset name and effective build configuration (`Debug`/`Release`/etc.).
fn cache_fingerprints_sync(
    cache_path: &Path,
    preset_name: &str,
    effective_config_hint: Option<&str>,
    cancel: &CancelToken,
    deadline: Option<Instant>,
) -> Result<(String, String, Option<String>), PinaraError> {
    let entries = match crate::persistence::read_file_bounded_sync(
        cache_path,
        MAX_CMAKE_CACHE_BYTES,
        Some(cancel),
        deadline,
    ) {
        Ok(raw) => {
            let content = String::from_utf8_lossy(&raw);
            parse_cmake_cache_entries(&content)
        }
        Err(PinaraError::FileIo { source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            HashMap::new()
        }
        Err(err) => return Err(err),
    };

    let resolved_cfg = effective_config_hint
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            entries
                .get("CMAKE_BUILD_TYPE")
                .filter(|s| !s.is_empty())
                .cloned()
        });

    let toolchain: String = [
        "CMAKE_C_COMPILER",
        "CMAKE_CXX_COMPILER",
        "CMAKE_ASM_COMPILER",
        "CMAKE_TOOLCHAIN_FILE",
        "CMAKE_GENERATOR",
        "CMAKE_MAKE_PROGRAM",
    ]
    .iter()
    .map(|k| {
        format!(
            "{k}={}\n",
            entries.get(*k).map(String::as_str).unwrap_or("")
        )
    })
    .collect();

    let mut sorted_entries: Vec<(&str, &str)> = entries
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    sorted_entries.sort_unstable_by_key(|&(k, _)| k);

    let mut cfg_payload = format!(
        "preset={preset_name}\nconfig={}\n",
        resolved_cfg.as_deref().unwrap_or("")
    );
    for (k, v) in sorted_entries {
        cfg_payload.push_str(k);
        cfg_payload.push('=');
        cfg_payload.push_str(v);
        cfg_payload.push('\n');
    }

    Ok((
        sha256_hex(toolchain.as_bytes()),
        sha256_hex(cfg_payload.as_bytes()),
        resolved_cfg,
    ))
}

pub(crate) const PRESET_CACHE_KEY: &str = "PINARA_CONFIGURE_PRESET";

pub(crate) fn validate_cached_preset_sync(
    source_dir: &Path,
    build_dir: &Path,
    preset_name: &str,
    environment: Option<&std::collections::BTreeMap<String, String>>,
) -> Result<bool, PinaraError> {
    let cache_path = build_dir.join("CMakeCache.txt");
    let cache = match super::read_cmake_cache_text(&cache_path) {
        Ok(raw) => parse_cmake_cache_entries(&raw),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(source) => {
            return Err(PinaraError::FileIo {
                path: cache_path,
                source,
            });
        }
    };
    validate_cached_preset(source_dir, build_dir, preset_name, environment, &cache)
}

fn validate_cached_preset(
    source_dir: &Path,
    build_dir: &Path,
    preset_name: &str,
    environment: Option<&std::collections::BTreeMap<String, String>>,
    cache: &HashMap<String, String>,
) -> Result<bool, PinaraError> {
    if let Some(owner) = cache.get(PRESET_CACHE_KEY) {
        if owner == preset_name {
            return Ok(true);
        }
        return Err(PinaraError::InvalidState(pinara_core::tr!(
            "engine.cmake.assess_preset_mismatch",
            build_dir = build_dir.display(),
            cached = owner,
            selected = preset_name
        )));
    }

    // An unmarked cache cannot reveal variables omitted by the previously selected preset.
    let catalog = super::load_cmake_presets_sync_with_env(source_dir, environment)?;
    if let Some(preset) = catalog.find_configure_preset(preset_name)
        && let Some(base) = preset.binary_dir.as_deref()
        && preset_directory_can_be_shared(base, build_dir, preset_name)
        && let Some(other) = catalog.configure_presets.iter().find(|other| {
            other.name != preset_name
                && other.is_selectable()
                && other
                    .binary_dir
                    .as_deref()
                    .is_some_and(|dir| FilePathKey::from_path(dir) == FilePathKey::from_path(base))
        })
    {
        return Err(PinaraError::InvalidState(pinara_core::tr!(
            "engine.cmake.assess_shared_preset_cache",
            build_dir = build_dir.display(),
            selected = preset_name,
            other = other.name
        )));
    }
    Ok(false)
}

fn preset_directory_can_be_shared(base: &Path, build_dir: &Path, preset_name: &str) -> bool {
    let base_key = FilePathKey::from_path(base);
    let build_key = FilePathKey::from_path(build_dir);
    if base_key == build_key {
        return true;
    }
    // Legacy <binaryDir>-<profile> isolation omits the preset name and can still collide.
    build_key
        .as_str()
        .strip_prefix(&format!("{}-", base_key.as_str()))
        .is_some_and(|profile| {
            FilePathKey::from_path(&super::isolated_build_dir_for_profile(
                base,
                preset_name,
                profile,
            )) == build_key
        })
}

fn parse_cmake_cache_entries(content: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("//") {
            continue;
        }
        let Some((lhs, value)) = trimmed.split_once('=') else {
            continue;
        };
        let key = lhs.split(':').next().unwrap_or("").trim();
        if !key.is_empty() {
            map.insert(key.to_string(), value.trim().to_string());
        }
    }
    map
}

#[allow(clippy::too_many_arguments)]
fn make_failure_outcome(
    request: &CmakeBuildRequest,
    build_dir: PathBuf,
    parallel_jobs: usize,
    configured_this_run: bool,
    kind: BuildFailureKind,
    headline: String,
    started_wall_ms: u64,
    started_mono: Instant,
    command_line_display: String,
    file_api: Option<CmakeFileApiSnapshot>,
    configure_result: Option<ProcessResult>,
    build_result: Option<ProcessResult>,
    target_name_override: Option<String>,
    dropped_log_chunks: u64,
) -> BuildRunOutcome {
    let exit_code = build_result
        .as_ref()
        .or(configure_result.as_ref())
        .and_then(|r| match r.status {
            ProcessExitStatus::Exited(c) => Some(c),
            _ => None,
        });
    make_cmake_outcome(
        request,
        build_dir,
        parallel_jobs,
        configured_this_run,
        BuildStatus::Failed { kind, headline },
        started_wall_ms,
        started_mono,
        command_line_display,
        file_api,
        configure_result,
        build_result,
        target_name_override,
        exit_code,
        dropped_log_chunks,
    )
}

#[allow(clippy::too_many_arguments)]
fn make_interrupted_outcome(
    request: &CmakeBuildRequest,
    build_dir: PathBuf,
    parallel_jobs: usize,
    configured_this_run: bool,
    status: BuildStatus,
    started_wall_ms: u64,
    started_mono: Instant,
    command_line_display: String,
    file_api: Option<CmakeFileApiSnapshot>,
    configure_result: Option<ProcessResult>,
    build_result: Option<ProcessResult>,
    dropped_log_chunks: u64,
) -> BuildRunOutcome {
    make_cmake_outcome(
        request,
        build_dir,
        parallel_jobs,
        configured_this_run,
        status,
        started_wall_ms,
        started_mono,
        command_line_display,
        file_api,
        configure_result,
        build_result,
        None,
        None,
        dropped_log_chunks,
    )
}

#[allow(clippy::too_many_arguments)]
fn make_cmake_outcome(
    request: &CmakeBuildRequest,
    build_dir: PathBuf,
    parallel_jobs: usize,
    configured_this_run: bool,
    status: BuildStatus,
    started_wall_ms: u64,
    started_mono: Instant,
    command_line_display: String,
    file_api: Option<CmakeFileApiSnapshot>,
    configure_result: Option<ProcessResult>,
    build_result: Option<ProcessResult>,
    target_name_override: Option<String>,
    exit_code: Option<i32>,
    dropped_log_chunks: u64,
) -> BuildRunOutcome {
    let effective_target = target_name_override.or_else(|| request.target_name.clone());
    let target_identity = Some(match &request.frontend {
        super::BuildFrontend::EspIdf(_) => {
            BuildTargetIdentity::for_esp_idf(&request.preset.name, effective_target.as_deref())
        }
        super::BuildFrontend::Cmake(_) | super::BuildFrontend::CmakeManaged { .. } => {
            BuildTargetIdentity::for_cmake(&request.preset.name, effective_target.as_deref())
        }
    });
    let summary = BuildRunSummary {
        task_id: request.task_id,
        workspace_id: request.workspace_id,
        workspace_epoch: request.workspace_epoch,
        action: request.action,
        target_identity,
        preset_name: request.preset.name.clone(),
        target_name: effective_target,
        build_dir,
        parallel_jobs,
        configured_this_run,
        status,
        started_at_ms: started_wall_ms,
        finished_at_ms: current_unix_ms(),
        duration_ms: started_mono.elapsed().as_millis() as u64,
        command_line_display,
        exit_code,
        verified_elf: None,
        artifact: None,
        source_modified_during_build: false,
        stdout_truncated: configure_result
            .as_ref()
            .is_some_and(|r| r.stdout_truncated)
            || build_result.as_ref().is_some_and(|r| r.stdout_truncated),
        stderr_truncated: configure_result
            .as_ref()
            .is_some_and(|r| r.stderr_truncated)
            || build_result.as_ref().is_some_and(|r| r.stderr_truncated),
        job_cleanup_error: build_result
            .as_ref()
            .and_then(|r| r.job_cleanup_error.clone())
            .or_else(|| {
                configure_result
                    .as_ref()
                    .and_then(|r| r.job_cleanup_error.clone())
            }),
    };
    BuildRunOutcome {
        summary,
        file_api,
        toolchain_verification: None,
        configure_result,
        build_result,
        diagnostics: DiagnosticCollection::default(),
        linker_overflows: Vec::new(),
        dropped_log_chunks,
    }
}

#[cfg(test)]
pub(crate) fn assert_interrupted_outcomes(
    build: impl Fn(BuildStatus, ProcessResult) -> BuildRunOutcome,
) {
    let stage = BuildStage::Build;
    for (status, exit) in [
        (
            BuildStatus::Cancelled { stage },
            ProcessExitStatus::Cancelled,
        ),
        (BuildStatus::TimedOut { stage }, ProcessExitStatus::TimedOut),
    ] {
        let result = ProcessResult {
            task_id: TaskId(1),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            executable: "tool".into(),
            args: vec![],
            working_directory: PathBuf::from("build"),
            status: exit,
            stdout: b"output".to_vec(),
            stderr: vec![],
            stdout_truncated: true,
            stderr_truncated: true,
            duration_ms: 1,
            pid: None,
            job_cleanup_error: Some("cleanup failure".into()),
        };
        let outcome = build(status.clone(), result);
        assert_eq!(outcome.summary.status, status);
        assert_eq!(outcome.dropped_log_chunks, 2);
        assert!(outcome.summary.stdout_truncated && outcome.summary.stderr_truncated);
        assert_eq!(
            outcome.summary.job_cleanup_error.as_deref(),
            Some("cleanup failure")
        );
        assert_eq!(outcome.build_result.unwrap().stdout, b"output");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmake::inspect_cmake_workspace_readonly;
    use crate::tools::{ToolDiscoveryOptions, probe_toolchains};
    use pinara_core::{BoundedLogBuffer, LogBufferLimits, ToolKind, UserToolsConfig};
    use std::time::UNIX_EPOCH;

    #[test]
    fn interrupted_outcomes_preserve_log_and_cleanup_fields() {
        let preset = CmakeConfigurePreset {
            name: "test".into(),
            display_name: None,
            description: None,
            hidden: false,
            origin: pinara_core::CmakePresetOrigin::ProjectPresets,
            source_file: "CMakePresets.json".into(),
            inherits_chain: vec![],
            generator: None,
            binary_dir_raw: None,
            binary_dir: None,
            toolchain_file_raw: None,
            toolchain_file: None,
            cache_variables: Default::default(),
            environment: Default::default(),
            condition_status: pinara_core::CmakePresetConditionStatus::AlwaysEnabled,
            issues: vec![],
        };
        let request = CmakeBuildRequest::new(
            TaskId(1),
            WorkspaceId(1),
            WorkspaceEpoch(1),
            BuildActionKind::Build,
            PathBuf::from("cmake"),
            PathBuf::from("."),
            preset,
        );
        crate::cmake::build::assert_interrupted_outcomes(|status, result| {
            make_interrupted_outcome(
                &request,
                "build".into(),
                4,
                true,
                status,
                0,
                Instant::now(),
                "tool".into(),
                None,
                None,
                Some(result),
                2,
            )
        });
    }

    #[tokio::test]
    async fn build_log_cumulative_count_survives_stage_transition() {
        let cancel = CancelToken::new();
        cancel.cancel();
        let (tx, mut rx) = mpsc::channel(4);
        let request = ProcessRequest::new(TaskId(1), PathBuf::from("unused"), PathBuf::from("."));
        let (result, total) = run_process_with_batched_logs(
            request,
            BuildStage::Build,
            Duration::from_millis(50),
            cancel,
            tx,
            7,
        )
        .await;
        assert!(matches!(result.status, ProcessExitStatus::Cancelled));
        assert_eq!(total, 7);
        assert_eq!(rx.recv().await.unwrap().dropped_chunks, 7);
    }

    #[tokio::test]
    async fn build_log_counts_each_queue_loss_once() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let dropped = Arc::new(AtomicU64::new(0));
        let (raw_tx, mut raw_rx) = mpsc::channel(1);
        for line in [b"first\n".as_slice(), b"second\n".as_slice()] {
            crate::process::drain_pipe_counted(
                Some(line),
                TaskId(1),
                pinara_core::OutputStream::Stdout,
                1024,
                Some(raw_tx.clone()),
                dropped.clone(),
            )
            .await;
        }
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
        let (tx, mut rx) = mpsc::channel(1);
        tx.try_send(BuildLogBatch {
            chunks: vec![],
            dropped_chunks: 0,
        })
        .unwrap();
        let mut pending = vec![BuildLogChunk {
            stage: BuildStage::Build,
            stream: BuildLogStream::Stdout,
            text_lossy: raw_rx.try_recv().unwrap().text_lossy,
            timestamp_ms: 0,
        }];
        flush_batch(&tx, &mut pending, &dropped);
        assert_eq!(dropped.load(Ordering::Relaxed), 2);
        rx.try_recv().unwrap();
        flush_batch(&tx, &mut pending, &dropped);
        let batch = rx.try_recv().unwrap();
        assert_eq!(batch.dropped_chunks, 2);
        let mut buffer = BoundedLogBuffer::default();
        buffer.reconcile_channel_dropped(batch.dropped_chunks);
        buffer.reconcile_channel_dropped(dropped.load(Ordering::Relaxed));
        assert_eq!(buffer.channel_dropped_chunks(), 2);
    }

    fn unique_b02_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("pinara-b02-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp b02 dir");
        dir
    }

    async fn detect_cmake_exe() -> PathBuf {
        let report = probe_toolchains(
            &UserToolsConfig::default(),
            ToolDiscoveryOptions::for_working_dir(std::env::current_dir().unwrap()),
            CancelToken::new(),
        )
        .await;
        report
            .ready_tool_path(ToolKind::Cmake)
            .expect("baseline machine must have CMake ready")
            .to_path_buf()
    }

    #[tokio::test]
    async fn multi_config_build_records_release_with_an_existing_debug_elf() {
        let cmake_exe = detect_cmake_exe().await;
        let dir = unique_b02_dir("multi-config");
        crate::cmake::arm_build::write_cmake(&dir, "pinara_minimal.elf", "cortex-m4", true);
        let presets_path = dir.join("CMakePresets.json");
        let mut presets: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&presets_path).unwrap()).unwrap();
        presets["configurePresets"][0]["generator"] = "Ninja Multi-Config".into();
        presets["configurePresets"][0]["cacheVariables"]["CMAKE_CONFIGURATION_TYPES"] =
            "Debug;Release".into();
        presets["configurePresets"][0]["cacheVariables"]["CMAKE_DEFAULT_BUILD_TYPE"] =
            "Release".into();
        presets["buildPresets"][0]["configuration"] = "Debug".into();
        presets["buildPresets"][1]["configurePreset"] = "Debug".into();
        presets["buildPresets"][1]["configuration"] = "Release".into();
        std::fs::write(&presets_path, serde_json::to_vec_pretty(&presets).unwrap()).unwrap();
        let inspection = inspect_cmake_workspace_readonly(dir.clone(), CancelToken::new())
            .await
            .unwrap();
        let preset = inspection.presets.find_configure_preset("Debug").unwrap();
        let build_dir = preset.binary_dir.as_ref().unwrap();
        let debug_path = build_dir.join("Debug/pinara_minimal.elf");
        let release_path = build_dir.join("Release/pinara_minimal.elf");
        let locks = BuildDirLockRegistry::new();
        let store = ArtifactStore::new(dir.join("artifact-cache"));
        let mut debug_bytes = Vec::new();

        for (index, configuration) in ["Debug", "Release", "Release"].into_iter().enumerate() {
            if index == 2 {
                std::fs::remove_file(&debug_path).unwrap();
            }
            let mut request = CmakeBuildRequest::new(
                TaskId(280 + index as u64),
                WorkspaceId(1),
                WorkspaceEpoch(1),
                BuildActionKind::Build,
                cmake_exe.clone(),
                dir.clone(),
                preset.clone(),
            );
            request.build_preset = inspection
                .presets
                .build_presets
                .iter()
                .find(|bp| bp.name == configuration)
                .cloned();
            request.target_name = Some("pinara_minimal.elf".to_string());
            request.parallel_jobs = 2;
            request.artifact_store = Some(store.clone());
            let (event_tx, _event_rx) = mpsc::unbounded_channel();
            let (log_tx, _log_rx) = mpsc::channel(64);
            let outcome = run_cmake_build_pipeline(
                request,
                locks.clone(),
                CancelToken::new(),
                event_tx,
                log_tx,
            )
            .await;
            assert!(outcome.summary.status.is_success(), "{:?}", outcome.summary);
            let expected_path = if configuration == "Debug" {
                &debug_path
            } else {
                &release_path
            };
            assert_eq!(
                &outcome.summary.verified_elf.as_ref().unwrap().path,
                expected_path
            );
            let artifact = outcome.summary.artifact.as_ref().unwrap();
            assert_eq!(&artifact.original_elf_path, expected_path);
            assert_eq!(
                std::fs::read(&artifact.snapshot_elf_path).unwrap(),
                std::fs::read(expected_path).unwrap()
            );
            assert!(
                outcome
                    .summary
                    .command_line_display
                    .contains(&format!("--config {configuration}"))
            );

            let snapshot = outcome.file_api.as_ref().unwrap();
            let mut default_bp = inspection.presets.build_presets[0].clone();
            default_bp.configuration = None;
            assert_eq!(
                build_configuration(preset, Some(&default_bp), snapshot),
                Some("Release")
            );
            assert_eq!(build_configuration(preset, None, snapshot), Some("Debug"));
            default_bp.hidden = true;
            assert_eq!(
                build_configuration(preset, Some(&default_bp), snapshot),
                Some("Debug")
            );
            if index == 0 {
                debug_bytes = std::fs::read(&debug_path).unwrap();
                assert!(!release_path.exists());
            } else if index == 1 {
                assert_eq!(std::fs::read(&debug_path).unwrap(), debug_bytes);
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn real_cmake_build_incremental_compile_and_link_failures() {
        let cmake_exe = detect_cmake_exe().await;
        // 1) ASCII + space path tests true incremental no-op build (Ninja "no work to do",
        //    ELF mtime unchanged), plus compile and link error classification.
        let dir = unique_b02_dir("space dir");
        crate::cmake::arm_build::write_cmake(&dir, "pinara_minimal.elf", "cortex-m4", true);

        let inspect = inspect_cmake_workspace_readonly(dir.clone(), CancelToken::new())
            .await
            .expect("readonly inspect");
        let debug_preset = inspect
            .presets
            .find_configure_preset("Debug")
            .expect("Debug preset")
            .clone();
        let debug_bp = inspect
            .presets
            .build_presets_for_configure("Debug")
            .first()
            .copied()
            .cloned();

        let locks = BuildDirLockRegistry::new();

        // 1. First build: needs configure + builds real ARM Cortex-M4 ELF
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let (log_tx, mut log_rx) = mpsc::channel(64);
        let mut req = CmakeBuildRequest::new(
            TaskId(201),
            WorkspaceId(1),
            WorkspaceEpoch(1),
            BuildActionKind::Build,
            cmake_exe.clone(),
            dir.clone(),
            debug_preset.clone(),
        );
        req.build_preset = debug_bp.clone();
        req.parallel_jobs = 2;
        let artifact_store = ArtifactStore::new(dir.join("pinara cache 快照"));
        req.artifact_store = Some(artifact_store.clone());

        let outcome1 =
            run_cmake_build_pipeline(req, locks.clone(), CancelToken::new(), event_tx, log_tx)
                .await;

        assert!(
            outcome1.summary.status.is_success(),
            "first build should succeed, got: {:?}",
            outcome1.summary.status
        );
        assert!(outcome1.summary.configured_this_run);
        assert_eq!(
            outcome1.summary.target_name.as_deref(),
            Some("pinara_minimal.elf")
        );
        let elf1 = outcome1
            .summary
            .verified_elf
            .as_ref()
            .expect("verified ARM ELF");
        assert!(!elf1.is_64bit);
        assert!(elf1.little_endian);
        assert_eq!(elf1.machine, 40);
        assert_eq!(elf1.machine_name, "ARM");
        assert!(elf1.byte_len > 0);
        assert!(elf1.path.is_file());

        // Verify separated critical events arrived including FileApiUpdated & Finished
        let mut saw_file_api = false;
        let mut saw_finished = false;
        while let Ok(ev) = event_rx.try_recv() {
            match ev {
                BuildEvent::FileApiUpdated(_) => saw_file_api = true,
                BuildEvent::Finished(_) => saw_finished = true,
                _ => {}
            }
        }
        assert!(saw_file_api);
        assert!(saw_finished);

        // Drain batched logs into BoundedLogBuffer
        let mut log_buf = BoundedLogBuffer::new(LogBufferLimits::default());
        while let Ok(batch) = log_rx.try_recv() {
            for chunk in batch.chunks {
                log_buf.push_chunk(
                    chunk.stage,
                    chunk.stream,
                    &chunk.text_lossy,
                    chunk.timestamp_ms,
                );
            }
        }
        log_buf.flush_pending(BuildStage::Completed, current_unix_ms());
        assert!(!log_buf.is_empty());

        // 2. Second incremental build: skips configure, succeeds even with unchanged ELF mtime
        let (event_tx2, _event_rx2) = mpsc::unbounded_channel();
        let (log_tx2, _log_rx2) = mpsc::channel(64);
        let mut req2 = CmakeBuildRequest::new(
            TaskId(202),
            WorkspaceId(1),
            WorkspaceEpoch(1),
            BuildActionKind::Build,
            cmake_exe.clone(),
            dir.clone(),
            debug_preset.clone(),
        );
        req2.build_preset = debug_bp.clone();
        req2.target_name = Some("pinara_minimal.elf".to_string());
        req2.parallel_jobs = 2;
        req2.artifact_store = Some(artifact_store.clone());

        let outcome2 =
            run_cmake_build_pipeline(req2, locks.clone(), CancelToken::new(), event_tx2, log_tx2)
                .await;
        assert!(
            outcome2.summary.status.is_success(),
            "incremental build should succeed: {:?}",
            outcome2.summary.status
        );
        assert!(
            !outcome2.summary.configured_this_run,
            "incremental build must skip redundant configure when up to date"
        );
        let elf2 = outcome2.summary.verified_elf.as_ref().expect("elf2");
        assert_eq!(
            elf2.mtime_changed,
            Some(false),
            "incremental no-op build unexpectedly changed ELF mtime; stdout:\n{}\nstderr:\n{}",
            outcome2
                .build_result
                .as_ref()
                .map(|r| r.stdout_lossy())
                .unwrap_or_default(),
            outcome2
                .build_result
                .as_ref()
                .map(|r| r.stderr_lossy())
                .unwrap_or_default(),
        );

        // B-03: both successes snapshot the same content-addressed ELF with embedded DWARF.
        let art1 = outcome1.summary.artifact.clone().expect("artifact1");
        let art2 = outcome2.summary.artifact.clone().expect("artifact2");
        let elf_bytes = std::fs::read(&elf2.path).unwrap();
        assert_eq!(art1.elf_sha256, sha256_hex(&elf_bytes));
        assert_eq!(art2.elf_sha256, art1.elf_sha256);
        assert_eq!(art2.snapshot_elf_path, art1.snapshot_elf_path);
        assert_ne!(art2.artifact_id, art1.artifact_id);
        assert!(
            art1.snapshot_elf_path
                .starts_with(artifact_store.root_dir())
        );
        assert!(
            art1.target_id
                .as_deref()
                .is_some_and(|id| id.starts_with("pinara_minimal.elf"))
        );
        assert!(art1.source_state.configured_this_run && !art2.source_state.configured_this_run);
        assert_eq!(art1.toolchain_fingerprint, art2.toolchain_fingerprint);
        assert_eq!(art1.toolchain_fingerprint.len(), 64);
        assert!(
            art1.supports_full_source_debug(),
            "Debug ELF must embed DWARF: {:?}",
            art1.debug_info
        );
        assert_eq!(artifact_store.list_records_sync().len(), 2);
        artifact_store.verify_snapshot_sync(&art1).unwrap();

        // 3. Introduce real C compile error -> CompileFailed
        std::fs::write(
            dir.join("main.c"),
            "int main(void) { int broken = ; return broken; }\n",
        )
        .unwrap();
        let (event_tx3, _event_rx3) = mpsc::unbounded_channel();
        let (log_tx3, _log_rx3) = mpsc::channel(64);
        let req3 = CmakeBuildRequest::new(
            TaskId(203),
            WorkspaceId(1),
            WorkspaceEpoch(1),
            BuildActionKind::Build,
            cmake_exe.clone(),
            dir.clone(),
            debug_preset.clone(),
        );
        let outcome3 =
            run_cmake_build_pipeline(req3, locks.clone(), CancelToken::new(), event_tx3, log_tx3)
                .await;
        assert!(
            matches!(
                outcome3.summary.status,
                BuildStatus::Failed {
                    kind: BuildFailureKind::CompileFailed,
                    ..
                }
            ),
            "expected CompileFailed, got {:?}",
            outcome3.summary.status
        );
        assert!(outcome3.summary.artifact.is_none());
        // Failed build leaves the last good snapshot untouched.
        artifact_store.verify_snapshot_sync(&art1).unwrap();

        // 4. Introduce real link error (undefined symbol) -> LinkFailed
        std::fs::write(
            dir.join("main.c"),
            "extern void missing_linker_symbol(void);\nint main(void) { missing_linker_symbol(); return 0; }\n",
        )
        .unwrap();
        let (event_tx4, _event_rx4) = mpsc::unbounded_channel();
        let (log_tx4, _log_rx4) = mpsc::channel(64);
        let req4 = CmakeBuildRequest::new(
            TaskId(204),
            WorkspaceId(1),
            WorkspaceEpoch(1),
            BuildActionKind::Build,
            cmake_exe.clone(),
            dir.clone(),
            debug_preset,
        );
        let outcome4 =
            run_cmake_build_pipeline(req4, locks.clone(), CancelToken::new(), event_tx4, log_tx4)
                .await;
        assert!(
            matches!(
                outcome4.summary.status,
                BuildStatus::Failed {
                    kind: BuildFailureKind::LinkFailed,
                    ..
                }
            ),
            "expected LinkFailed, got {:?}",
            outcome4.summary.status
        );

        let _ = std::fs::remove_dir_all(&dir);

        // 5) Chinese + space workspace path must also configure, build, and produce valid ARM ELF
        let cn_dir = unique_b02_dir("实测 构建");
        crate::cmake::arm_build::write_cmake(&cn_dir, "pinara_minimal.elf", "cortex-m4", true);
        let cn_inspect = inspect_cmake_workspace_readonly(cn_dir.clone(), CancelToken::new())
            .await
            .expect("cn readonly inspect");
        let cn_preset = cn_inspect
            .presets
            .find_configure_preset("Debug")
            .expect("cn Debug preset")
            .clone();
        let (cn_ev_tx, _cn_ev_rx) = mpsc::unbounded_channel();
        let (cn_log_tx, _cn_log_rx) = mpsc::channel(64);
        let cn_req = CmakeBuildRequest::new(
            TaskId(205),
            WorkspaceId(2),
            WorkspaceEpoch(1),
            BuildActionKind::Build,
            cmake_exe,
            cn_dir.clone(),
            cn_preset,
        );
        let cn_outcome =
            run_cmake_build_pipeline(cn_req, locks, CancelToken::new(), cn_ev_tx, cn_log_tx).await;
        assert!(
            cn_outcome.summary.status.is_success(),
            "Chinese + space path build must succeed: {:?}",
            cn_outcome.summary.status
        );
        let cn_elf = cn_outcome
            .summary
            .verified_elf
            .as_ref()
            .expect("cn verified ARM ELF");
        assert_eq!(cn_elf.machine_name, "ARM");
        assert!(cn_elf.path.is_file());

        let _ = std::fs::remove_dir_all(&cn_dir);
    }

    #[tokio::test]
    async fn incompatible_build_dir_stops_without_deleting_old_directory() {
        let cmake_exe = detect_cmake_exe().await;
        let dir = unique_b02_dir("incompatible-cache");
        crate::cmake::arm_build::write_cmake(&dir, "pinara_minimal.elf", "cortex-m4", true);

        let inspect = inspect_cmake_workspace_readonly(dir.clone(), CancelToken::new())
            .await
            .expect("inspect");
        let debug_preset = inspect
            .presets
            .find_configure_preset("Debug")
            .expect("Debug preset")
            .clone();
        let build_dir = debug_preset.binary_dir.clone().expect("binary_dir");
        std::fs::create_dir_all(&build_dir).unwrap();
        let sentinel = build_dir.join("user_sentinel.txt");
        std::fs::write(&sentinel, "do-not-delete").unwrap();
        std::fs::write(
            build_dir.join("CMakeCache.txt"),
            format!(
                "CMAKE_HOME_DIRECTORY:INTERNAL={}\nCMAKE_GENERATOR:INTERNAL=Unix Makefiles\n",
                dir.display()
            ),
        )
        .unwrap();

        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let (log_tx, _log_rx) = mpsc::channel(32);
        let req = CmakeBuildRequest::new(
            TaskId(210),
            WorkspaceId(1),
            WorkspaceEpoch(1),
            BuildActionKind::Build,
            cmake_exe,
            dir.clone(),
            debug_preset,
        );
        let outcome = run_cmake_build_pipeline(
            req,
            BuildDirLockRegistry::new(),
            CancelToken::new(),
            event_tx,
            log_tx,
        )
        .await;

        assert!(
            matches!(
                outcome.summary.status,
                BuildStatus::Failed {
                    kind: BuildFailureKind::BuildDirIncompatible,
                    ..
                }
            ),
            "expected BuildDirIncompatible, got {:?}",
            outcome.summary.status
        );
        assert!(
            sentinel.is_file(),
            "Pinara must NEVER auto-delete an incompatible build directory"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn same_build_dir_mutex_blocks_concurrent_build_and_releases_on_drop() {
        let cmake_exe = detect_cmake_exe().await;
        let dir = unique_b02_dir("mutex");
        crate::cmake::arm_build::write_cmake(&dir, "pinara_minimal.elf", "cortex-m4", true);

        let inspect = inspect_cmake_workspace_readonly(dir.clone(), CancelToken::new())
            .await
            .expect("inspect");
        let debug_preset = inspect
            .presets
            .find_configure_preset("Debug")
            .expect("Debug preset")
            .clone();
        let build_dir = debug_preset.binary_dir.clone().expect("binary_dir");

        let locks = BuildDirLockRegistry::new();
        let guard = locks
            .try_acquire(&build_dir, TaskId(999), "先行构建")
            .expect("acquire first lock");

        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let (log_tx, _log_rx) = mpsc::channel(32);
        let req = CmakeBuildRequest::new(
            TaskId(220),
            WorkspaceId(1),
            WorkspaceEpoch(1),
            BuildActionKind::ConfigureOnly,
            cmake_exe,
            dir.clone(),
            debug_preset,
        );
        let outcome =
            run_cmake_build_pipeline(req, locks.clone(), CancelToken::new(), event_tx, log_tx)
                .await;

        assert!(matches!(
            outcome.summary.status,
            BuildStatus::Failed {
                kind: BuildFailureKind::BuildDirBusy,
                ..
            }
        ));
        assert!(locks.active_lock(&build_dir).is_some());

        drop(guard);
        assert!(locks.active_lock(&build_dir).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn cancelling_real_cmake_build_terminates_grandchild_process_tree() {
        use crate::platform::windows::is_process_alive;

        let cmake_exe = detect_cmake_exe().await;
        let dir = unique_b02_dir("cancel-tree");
        crate::cmake::arm_build::write_cmake(&dir, "pinara_minimal.elf", "cortex-m4", true);

        // Append a slow custom target (USES_TERMINAL) depended on by pinara_minimal.elf
        // so Ninja streams immediately and executes it during the Build stage.
        let slow_ps1 = dir.join("slow_step.ps1");
        let pid_file = dir.join("gc_pid.txt");
        let pid_file_escaped = pid_file.display().to_string().replace('\'', "''");
        std::fs::write(
            &slow_ps1,
            format!(
                "$gc = Start-Process -FilePath powershell.exe -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 60' -PassThru -WindowStyle Hidden\nSet-Content -Path '{pid_file_escaped}' -Value $gc.Id -Encoding ASCII\nWrite-Output ('BUILD_GC_PID=' + $gc.Id)\n[Console]::Out.Flush()\nStart-Sleep -Seconds 60\n"
            ),
        )
        .unwrap();

        let mut cmakelists = std::fs::read_to_string(dir.join("CMakeLists.txt")).unwrap();
        cmakelists.push_str(
            "\nadd_custom_target(slow_cancel_probe\n  COMMAND powershell.exe -NoProfile -ExecutionPolicy Bypass -File \"${CMAKE_CURRENT_SOURCE_DIR}/slow_step.ps1\"\n  USES_TERMINAL\n)\nadd_dependencies(pinara_minimal.elf slow_cancel_probe)\n",
        );
        std::fs::write(dir.join("CMakeLists.txt"), cmakelists).unwrap();

        let inspect = inspect_cmake_workspace_readonly(dir.clone(), CancelToken::new())
            .await
            .expect("inspect");
        let debug_preset = inspect
            .presets
            .find_configure_preset("Debug")
            .expect("Debug preset")
            .clone();

        let locks = BuildDirLockRegistry::new();

        // Configure and start building `pinara_minimal.elf` (which triggers `slow_cancel_probe`)
        let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
        let (log_tx, mut log_rx) = mpsc::channel(64);
        let cancel = CancelToken::new();
        let cancel_trigger = cancel.clone();

        let mut req = CmakeBuildRequest::new(
            TaskId(231),
            WorkspaceId(1),
            WorkspaceEpoch(1),
            BuildActionKind::ConfigureAndBuild,
            cmake_exe,
            dir.clone(),
            debug_preset.clone(),
        );
        req.target_name = Some("pinara_minimal.elf".to_string());
        req.log_batch_interval = Duration::from_millis(20);

        let build_dir = debug_preset.binary_dir.clone().unwrap();
        let locks_for_task = locks.clone();
        let handle = tokio::spawn(async move {
            run_cmake_build_pipeline(req, locks_for_task, cancel, ev_tx, log_tx).await
        });

        let mut gc_pid: Option<u32> = None;
        let deadline = tokio::time::sleep(Duration::from_secs(20));
        tokio::pin!(deadline);

        loop {
            if let Ok(raw) = std::fs::read_to_string(&pid_file)
                && let Ok(pid) = raw.trim().parse::<u32>()
            {
                gc_pid = Some(pid);
                break;
            }
            tokio::select! {
                Some(_batch) = log_rx.recv() => {}
                () = tokio::time::sleep(Duration::from_millis(50)) => {}
                () = &mut deadline => break,
            }
        }

        let gc_pid = gc_pid.expect("must observe grandchild PID emitted during CMake build");
        assert!(
            is_process_alive(gc_pid),
            "grandchild should be alive before cancel"
        );

        let cancel_start = Instant::now();
        cancel_trigger.cancel();
        let outcome = handle.await.expect("pipeline join");
        assert!(
            matches!(
                outcome.summary.status,
                BuildStatus::Cancelled {
                    stage: BuildStage::Build
                }
            ),
            "expected Cancelled at Build stage, got {:?}",
            outcome.summary.status
        );
        assert!(
            cancel_start.elapsed() < Duration::from_secs(3),
            "cancellation cleanup took too long: {:?}",
            cancel_start.elapsed()
        );

        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(
            !is_process_alive(gc_pid),
            "grandchild PID {gc_pid} survived CMake build cancellation!"
        );
        assert!(
            locks.active_lock(&build_dir).is_none(),
            "build directory mutex must be released after cancellation"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn b04_real_toolchain_extracts_configure_compile_undefined_ref_and_ram_overflow_diagnostics()
     {
        use pinara_core::{
            ColumnUnit, DiagnosticPhase, DiagnosticSeverity, DiagnosticSource,
            diagnostic_column_to_char_index,
        };

        let cmake_exe = detect_cmake_exe().await;
        let dir = unique_b02_dir("B04 诊断 导航");
        crate::cmake::arm_build::write_cmake(&dir, "pinara_minimal.elf", "cortex-m4", true);
        let locks = BuildDirLockRegistry::new();

        // 1) Real CMake configure error in CMakeLists.txt
        let orig_cmakelists = std::fs::read_to_string(dir.join("CMakeLists.txt")).unwrap();
        let broken_cmakelists =
            format!("{orig_cmakelists}\nmessage(FATAL_ERROR \"b04_cfg_broken\")\n");
        std::fs::write(dir.join("CMakeLists.txt"), &broken_cmakelists).unwrap();

        let inspect = inspect_cmake_workspace_readonly(dir.clone(), CancelToken::new())
            .await
            .expect("readonly inspect");
        let debug_preset = inspect
            .presets
            .find_configure_preset("Debug")
            .expect("Debug preset")
            .clone();

        let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
        let (log_tx, _log_rx) = mpsc::channel(64);
        let cfg_req = CmakeBuildRequest::new(
            TaskId(401),
            WorkspaceId(4),
            WorkspaceEpoch(1),
            BuildActionKind::ConfigureOnly,
            cmake_exe.clone(),
            dir.clone(),
            debug_preset.clone(),
        );
        let cfg_outcome =
            run_cmake_build_pipeline(cfg_req, locks.clone(), CancelToken::new(), ev_tx, log_tx)
                .await;
        assert!(matches!(
            cfg_outcome.summary.status,
            BuildStatus::Failed {
                kind: BuildFailureKind::ConfigureFailed,
                ..
            }
        ));
        let cfg_diag = cfg_outcome
            .diagnostics
            .items
            .iter()
            .find(|d| {
                d.phase == DiagnosticPhase::Configure && d.severity == DiagnosticSeverity::Error
            })
            .expect("expected structured CMake configure error diagnostic");
        assert_eq!(cfg_diag.source, DiagnosticSource::CmakeConfigure);
        assert!(
            cfg_diag.is_navigable(),
            "configure diag must resolve to existing CMakeLists.txt: {cfg_diag:?}"
        );
        assert_eq!(
            FilePathKey::from_path(cfg_diag.resolved_path.as_ref().unwrap()),
            FilePathKey::from_path(&dir.join("CMakeLists.txt"))
        );
        assert!(cfg_diag.message.contains("b04_cfg_broken"));

        // Restore valid CMakeLists.txt
        std::fs::write(dir.join("CMakeLists.txt"), &orig_cmakelists).unwrap();

        // 2) Real Arm-GCC compile error + warning in a Chinese/space workspace + spaced header subdir
        //    with CJK + emoji line (MinGW GCC `#include` uses ANSI open(), so header subdir name is ASCII+space
        //    inside the Chinese+space+drive workspace root).
        let sub_dir = dir.join("sub dir");
        std::fs::create_dir_all(&sub_dir).unwrap();
        let header_path = sub_dir.join("sensor.h");
        let err_line = "/* 中文 😀 */ static inline int read_sensor(void) { int unused_v = 0; return b04_undeclared; }";
        std::fs::write(&header_path, format!("#pragma once\n{err_line}\n")).unwrap();
        std::fs::write(
            dir.join("main.c"),
            "#include \"sub dir/sensor.h\"\nint main(void) { return read_sensor(); }\n",
        )
        .unwrap();

        let (ev_tx2, _ev_rx2) = mpsc::unbounded_channel();
        let (log_tx2, _log_rx2) = mpsc::channel(64);
        let cmp_req = CmakeBuildRequest::new(
            TaskId(402),
            WorkspaceId(4),
            WorkspaceEpoch(1),
            BuildActionKind::Build,
            cmake_exe.clone(),
            dir.clone(),
            debug_preset.clone(),
        );
        let cmp_outcome =
            run_cmake_build_pipeline(cmp_req, locks.clone(), CancelToken::new(), ev_tx2, log_tx2)
                .await;
        assert!(matches!(
            cmp_outcome.summary.status,
            BuildStatus::Failed {
                kind: BuildFailureKind::CompileFailed,
                ..
            }
        ));
        let cmp_err = cmp_outcome
            .diagnostics
            .items
            .iter()
            .find(|d| {
                d.phase == DiagnosticPhase::Compile && d.severity == DiagnosticSeverity::Error
            })
            .expect("expected structured GCC compile error");
        assert_eq!(cmp_err.source, DiagnosticSource::Compiler);
        assert!(
            cmp_err.is_navigable(),
            "compile error must resolve to existing sensor.h: {cmp_err:?}"
        );
        assert_eq!(
            FilePathKey::from_path(cmp_err.resolved_path.as_ref().unwrap()),
            FilePathKey::from_path(&header_path)
        );
        assert_eq!(cmp_err.line, Some(2));
        let col = cmp_err.column.expect("GCC must report column");
        let char_idx = diagnostic_column_to_char_index(err_line, col, ColumnUnit::Display);
        let slice_from_col: String = err_line.chars().skip(char_idx).take(14).collect();
        assert_eq!(
            slice_from_col, "b04_undeclared",
            "display column {col} must land exactly on b04_undeclared (got `{slice_from_col}`)"
        );
        assert!(
            cmp_outcome
                .diagnostics
                .items
                .iter()
                .any(|d| d.severity == DiagnosticSeverity::Warning
                    && d.code.as_deref() == Some("-Wunused-variable")),
            "expected -Wunused-variable warning in {:?}",
            cmp_outcome.diagnostics.items
        );

        // 3) Real Arm-LD undefined reference with resolved source path + line
        std::fs::write(
            dir.join("main.c"),
            "extern void b04_missing_link_fn(void);\nint main(void) {\n    b04_missing_link_fn();\n    return 0;\n}\n",
        )
        .unwrap();
        let (ev_tx3, _ev_rx3) = mpsc::unbounded_channel();
        let (log_tx3, _log_rx3) = mpsc::channel(64);
        let undef_req = CmakeBuildRequest::new(
            TaskId(403),
            WorkspaceId(4),
            WorkspaceEpoch(1),
            BuildActionKind::Build,
            cmake_exe.clone(),
            dir.clone(),
            debug_preset.clone(),
        );
        let undef_outcome = run_cmake_build_pipeline(
            undef_req,
            locks.clone(),
            CancelToken::new(),
            ev_tx3,
            log_tx3,
        )
        .await;
        assert!(matches!(
            undef_outcome.summary.status,
            BuildStatus::Failed {
                kind: BuildFailureKind::LinkFailed,
                ..
            }
        ));
        let link_undef = undef_outcome
            .diagnostics
            .items
            .iter()
            .find(|d| d.phase == DiagnosticPhase::Link && d.message.contains("b04_missing_link_fn"))
            .expect("expected structured linker undefined reference");
        assert_eq!(link_undef.source, DiagnosticSource::Linker);
        assert!(
            link_undef.is_navigable(),
            "undefined reference must resolve to existing main.c: {link_undef:?}"
        );
        assert_eq!(
            FilePathKey::from_path(link_undef.resolved_path.as_ref().unwrap()),
            FilePathKey::from_path(&dir.join("main.c"))
        );
        assert_eq!(link_undef.line, Some(3));

        // 4) Real Arm-LD RAM overflow (> 96K RAM in stm32f4_min.ld) preserving raw section/region/bytes
        std::fs::write(
            dir.join("main.c"),
            "volatile unsigned char g_b04_ram_overflow[128 * 1024];\nint main(void) { g_b04_ram_overflow[0] = 1; return (int)g_b04_ram_overflow[0]; }\n",
        )
        .unwrap();
        let (ev_tx4, _ev_rx4) = mpsc::unbounded_channel();
        let (log_tx4, _log_rx4) = mpsc::channel(64);
        let ov_req = CmakeBuildRequest::new(
            TaskId(404),
            WorkspaceId(4),
            WorkspaceEpoch(1),
            BuildActionKind::Build,
            cmake_exe,
            dir.clone(),
            debug_preset,
        );
        let ov_outcome =
            run_cmake_build_pipeline(ov_req, locks, CancelToken::new(), ev_tx4, log_tx4).await;
        assert!(matches!(
            ov_outcome.summary.status,
            BuildStatus::Failed {
                kind: BuildFailureKind::LinkFailed,
                ..
            }
        ));
        let ov_diag = ov_outcome
            .diagnostics
            .items
            .iter()
            .find(|d| d.phase == DiagnosticPhase::Link && d.memory_overflow.is_some())
            .expect("expected structured linker RAM overflow diagnostic");
        let ov = ov_diag.memory_overflow.as_ref().unwrap();
        assert_eq!(ov.region.as_deref(), Some("RAM"));
        assert!(
            ov.section.is_some(),
            "must preserve raw section name: {ov:?}"
        );
        assert!(
            ov.overflow_bytes.is_some_and(|b| b > 0),
            "must preserve raw overflow bytes: {ov:?}"
        );
        assert!(
            ov.raw_lines.iter().any(|l| l.contains("overflowed by")),
            "must preserve verbatim linker lines: {ov:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
