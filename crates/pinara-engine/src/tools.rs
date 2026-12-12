pub mod keil_st_discovery;

#[cfg(all(test, windows))]
#[path = "tools/tests.rs"]
mod discovery_tests;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use pinara_core::{
    CompilerFamily, CompilerProfileSpec, DEFAULT_TOOL_PROBE_TIMEOUT_SECS,
    DeviceBackendToolCandidate, DeviceBackendToolKind, FilePathKey, HostToolDetection,
    HostToolKind, OutputLimits, ProcessExitStatus, ProcessRequest, TaskId, ToolCandidate,
    ToolDetectionEntry, ToolKind, ToolPathSource, ToolProbeStatus, ToolVersionParseResult,
    ToolchainProbeReport, UserToolsConfig, candidate_openocd_scripts_dirs, compute_version_drift,
    parse_compiler_version_output, parse_host_tool_version, parse_tool_version,
    strip_windows_verbatim_prefix,
};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::persistence::current_unix_ms;
use crate::process::{CancelToken, ProcessRunner};
pub use keil_st_discovery::{
    EcosystemScanOptions, LocalEcosystemScanResult, build_openocd_installation,
    collect_keil_compiler_seeds, collect_keil_compiler_seeds_filtered,
    discover_keil_mdk_installation, discover_keil_mdk_installation_filtered,
    discover_local_ecosystem_readonly, discover_local_ecosystem_readonly_sync,
    discover_st_ecosystem, discover_st_ecosystem_filtered, find_companion_binary,
    infer_compiler_root_from_exe,
};

const MAX_TOOL_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_RAW_PREVIEW_CHARS: usize = 600;
const MAX_CONCURRENT_TOOL_PROBES: usize = 6;

static PROBE_TASK_COUNTER: AtomicU64 = AtomicU64::new(100_000);

/// Options governing read-only toolchain discovery and `--version` probing.
#[derive(Debug, Clone)]
pub struct ToolDiscoveryOptions {
    /// Working directory passed to `ProcessRunner` during `--version` checks.
    pub working_dir: PathBuf,
    /// Optional explicit `PATH` value (defaults to current process `PATH` env when `None`).
    pub search_path_env: Option<OsString>,
    /// Extra directories to inspect in addition to `UserToolsConfig::extra_search_dirs`.
    pub extra_search_dirs: Vec<PathBuf>,
    /// Whether to scan well-known Windows installation folders (Program Files, WinGet, ST, etc.).
    pub include_system_common_dirs: bool,
    /// When true (used in deterministic automated tests), also discover `<id>.cmd` shims.
    pub include_cmd_shims: bool,
    /// Wall-clock timeout per individual `--version` invocation.
    pub timeout: Duration,
    /// Monotonic epoch echoed back in `ToolchainProbeReport` for stale-result protection.
    pub probe_epoch: u64,
}

impl ToolDiscoveryOptions {
    pub fn isolated() -> Self {
        Self::for_working_dir(isolated_tool_probe_working_dir())
    }

    pub fn for_working_dir(working_dir: PathBuf) -> Self {
        Self {
            working_dir,
            search_path_env: None,
            extra_search_dirs: Vec::new(),
            include_system_common_dirs: true,
            include_cmd_shims: false,
            timeout: Duration::from_secs(DEFAULT_TOOL_PROBE_TIMEOUT_SECS),
            probe_epoch: 0,
        }
    }
}

impl Default for ToolDiscoveryOptions {
    fn default() -> Self {
        Self::isolated()
    }
}

/// Returns an application-controlled empty working directory outside any user workspace so
/// host `--version` / `--vsn` probes never trigger Windows current-directory DLL search inside
/// an open or Restricted-Mode workspace (`T2-02` / `T2-04` P1-1).
pub fn isolated_tool_probe_working_dir() -> PathBuf {
    let preferred = crate::packs::default_pack_cache_dir().join("tool-probe-cwd");
    if std::fs::create_dir_all(&preferred).is_ok() {
        return strip_windows_verbatim_prefix(&preferred);
    }
    let fallback_tmp = std::env::temp_dir().join("pinara-tool-probe-cwd");
    if std::fs::create_dir_all(&fallback_tmp).is_ok() {
        return strip_windows_verbatim_prefix(&fallback_tmp);
    }
    #[cfg(windows)]
    {
        let sys_root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let sys32 = sys_root.join("System32");
        if sys32.is_dir() {
            return sys32;
        }
    }
    std::env::temp_dir()
}

/// Checks whether `candidate` equals or resides inside `dir` using normalized `FilePathKey`s
/// without resolving relative paths against the host process current directory.
pub fn path_is_inside_dir(candidate: &Path, dir: &Path) -> bool {
    if !dir.is_absolute() || !candidate.is_absolute() {
        return false;
    }
    let norm_dir = normalize_display_path(dir);
    let norm_cand = if candidate.exists() {
        normalize_display_path(candidate)
    } else if let (Some(parent), Some(name)) = (candidate.parent(), candidate.file_name()) {
        normalize_display_path(parent).join(name)
    } else {
        strip_windows_verbatim_prefix(candidate)
    };
    let dir_key = FilePathKey::from_path(&norm_dir);
    let cand_key = FilePathKey::from_path(&norm_cand);
    if cand_key == dir_key {
        return true;
    }
    let sep = std::path::MAIN_SEPARATOR;
    let prefix = if dir_key.as_str().ends_with(sep) {
        dir_key.as_str().to_string()
    } else {
        format!("{}{sep}", dir_key.as_str())
    };
    cand_key.as_str().starts_with(&prefix)
}

#[derive(Debug, Clone)]
struct CandidateSeed {
    kind: ToolKind,
    path: PathBuf,
    source: ToolPathSource,
    order: usize,
}

/// Discovers and probes all 6 embedded development tools concurrently using `ProcessRunner`.
///
/// - Never fakes missing tools or silently falls back when a user-configured path is invalid.
/// - All external `--version` commands run via `ProcessRunner` with timeout, cancellation, and
///   Windows Job Object process-tree cleanup.
pub async fn probe_toolchains(
    config: &UserToolsConfig,
    options: ToolDiscoveryOptions,
    cancel: CancelToken,
) -> ToolchainProbeReport {
    probe_toolchains_isolated(config, options, None, cancel).await
}

/// Same as `probe_toolchains`, strictly isolating probe processes in `isolated_tool_probe_working_dir()`,
/// requiring absolute paths, and excluding any candidate inside `untrusted_workspace_root`.
pub async fn probe_toolchains_isolated(
    config: &UserToolsConfig,
    options: ToolDiscoveryOptions,
    untrusted_workspace_root: Option<&Path>,
    cancel: CancelToken,
) -> ToolchainProbeReport {
    let probe_epoch = options.probe_epoch;
    let timeout = options.timeout;
    let probe_cwd = isolated_tool_probe_working_dir();
    let untrusted_root = untrusted_workspace_root.map(Path::to_path_buf);

    let mut report = ToolchainProbeReport::new(probe_epoch, current_unix_ms());
    if cancel.is_cancelled() {
        for &kind in ToolKind::ALL {
            report.entries.insert(
                kind,
                ToolDetectionEntry {
                    kind,
                    configured_path: config.configured_path(kind).map(Path::to_path_buf),
                    active: None,
                    candidates: Vec::new(),
                    version_drift: None,
                },
            );
        }
        return report;
    }

    let config_for_scan = config.clone();
    let options_for_scan = options.clone();
    let cancel_for_scan = cancel.clone();
    let untrusted_for_scan = untrusted_root.clone();
    let (seeds, eco_scan, keil_compiler_seeds, extended_cli_seeds) =
        tokio::task::spawn_blocking(move || {
            let seeds = discover_all_candidate_seeds(
                &config_for_scan,
                &options_for_scan,
                untrusted_for_scan.as_deref(),
                &cancel_for_scan,
            );
            let eco = discover_local_ecosystem_readonly_sync(
                &config_for_scan,
                &EcosystemScanOptions {
                    include_system_common_dirs: options_for_scan.include_system_common_dirs,
                    include_cmd_shims: options_for_scan.include_cmd_shims,
                    extra_search_dirs: options_for_scan.extra_search_dirs.clone(),
                    pack_cache_dir: None,
                    untrusted_workspace_root: untrusted_for_scan.clone(),
                },
                &cancel_for_scan,
            );
            let mut all_extra = config_for_scan.extra_search_dirs.clone();
            all_extra.extend(options_for_scan.extra_search_dirs.iter().cloned());
            let keil_seeds = collect_keil_compiler_seeds_filtered(
                eco.keil_mdk.as_ref(),
                &config_for_scan,
                &all_extra,
                options_for_scan.include_cmd_shims,
                untrusted_for_scan.as_deref(),
            );
            let ext_seeds = discover_extended_cli_host_seeds(
                &config_for_scan,
                &options_for_scan,
                &eco,
                untrusted_for_scan.as_deref(),
                &cancel_for_scan,
            );
            (seeds, eco, keil_seeds, ext_seeds)
        })
        .await
        .unwrap_or_else(|_| {
            (
                Vec::new(),
                LocalEcosystemScanResult {
                    keil_mdk: None,
                    st_ecosystem: Default::default(),
                    cmsis_packs: Default::default(),
                    duration_ms: 0,
                },
                Vec::new(),
                Vec::new(),
            )
        });

    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_TOOL_PROBES));
    let mut join_set = JoinSet::new();

    for seed in seeds {
        let permit_sem = Arc::clone(&semaphore);
        let wd = probe_cwd.clone();
        let untrusted = untrusted_root.clone();
        let token = cancel.clone();
        join_set.spawn(async move {
            let _permit = permit_sem.acquire_owned().await.ok();
            let candidate = probe_single_tool_with_policy(
                seed.kind,
                seed.path,
                seed.source,
                wd,
                untrusted.as_deref(),
                timeout,
                token,
            )
            .await;
            (seed.order, candidate)
        });
    }

    let mut keil_join_set = JoinSet::new();
    let include_shims = options.include_cmd_shims;
    for (idx, (family, exe_path, root_dir, source)) in keil_compiler_seeds.into_iter().enumerate() {
        let permit_sem = Arc::clone(&semaphore);
        let wd = probe_cwd.clone();
        let untrusted = untrusted_root.clone();
        let token = cancel.clone();
        keil_join_set.spawn(async move {
            let _permit = permit_sem.acquire_owned().await.ok();
            let spec = probe_keil_compiler_profile(
                family,
                exe_path,
                root_dir,
                source,
                wd,
                untrusted.as_deref(),
                timeout,
                include_shims,
                token,
            )
            .await;
            (idx, spec)
        });
    }

    let mut ext_join_set = JoinSet::new();
    let mut extended_by_kind: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for (kind, exe_path, source) in extended_cli_seeds {
        extended_by_kind
            .entry(kind)
            .or_default()
            .push((exe_path, source));
    }
    for (kind, candidates) in extended_by_kind {
        let permit_sem = Arc::clone(&semaphore);
        let wd = probe_cwd.clone();
        let untrusted = untrusted_root.clone();
        let token = cancel.clone();
        ext_join_set.spawn(async move {
            let _permit = permit_sem.acquire_owned().await.ok();
            let mut first_failure = None;
            for (exe_path, source) in candidates {
                let detection = probe_extended_cli_host_tool(
                    kind,
                    exe_path,
                    source,
                    wd.clone(),
                    untrusted.as_deref(),
                    timeout,
                    token.clone(),
                )
                .await;
                if detection.available {
                    return detection;
                }
                first_failure.get_or_insert(detection);
                if token.is_cancelled() {
                    break;
                }
            }
            first_failure.unwrap_or_else(|| HostToolDetection::missing(kind))
        });
    }

    let collect_core = async move {
        let mut grouped: BTreeMap<ToolKind, Vec<(usize, ToolCandidate)>> = BTreeMap::new();
        while let Some(joined) = join_set.join_next().await {
            if let Ok((order, candidate)) = joined {
                grouped
                    .entry(candidate.kind)
                    .or_default()
                    .push((order, candidate));
            }
        }
        grouped
    };
    let mut grouped = collect_core.await;

    let mut probed_keil_profiles: Vec<(usize, CompilerProfileSpec)> = Vec::new();
    while let Some(joined) = keil_join_set.join_next().await {
        if let Ok((idx, Some(spec))) = joined {
            probed_keil_profiles.push((idx, spec));
        }
    }
    probed_keil_profiles.sort_by_key(|(idx, _)| *idx);

    let mut probed_ext_tools: BTreeMap<HostToolKind, HostToolDetection> = BTreeMap::new();
    while let Some(joined) = ext_join_set.join_next().await {
        if let Ok(det) = joined {
            probed_ext_tools.insert(det.kind, det);
        }
    }

    for &kind in ToolKind::ALL {
        let mut items = grouped.remove(&kind).unwrap_or_default();
        items.sort_by_key(|(order, _)| *order);
        let candidates: Vec<ToolCandidate> = items.into_iter().map(|(_, c)| c).collect();

        let configured_path = config.configured_path(kind).map(normalize_display_path);
        let active = select_active_candidate(configured_path.as_deref(), &candidates);

        let version_drift = active.as_ref().and_then(|cand| {
            if cand.status.is_available() {
                compute_version_drift(config.last_verified_version(kind), cand.version.as_deref())
            } else {
                None
            }
        });

        report.entries.insert(
            kind,
            ToolDetectionEntry {
                kind,
                configured_path,
                active,
                candidates,
                version_drift,
            },
        );
    }

    // Populate structured OpenOCD installation (`executable`, `scripts_dir`, `version`).
    if let Some(openocd_active) = report
        .entries
        .get(&ToolKind::OpenOcd)
        .and_then(|e| e.active.as_ref())
        .filter(|c| c.status.is_available())
    {
        report.openocd = Some(build_openocd_installation(
            &openocd_active.path,
            openocd_active.version.as_deref().unwrap_or_default(),
            config,
        ));
    }

    // Assemble `compiler_profiles` (`ArmGnu` + `KeilAc6` + `KeilAc5`) with unique deterministic IDs.
    let mut raw_profiles: Vec<CompilerProfileSpec> = Vec::new();
    if let Some(gcc_entry) = report.entries.get(&ToolKind::ArmGcc) {
        let mut ordered_gcc: Vec<&ToolCandidate> = Vec::new();
        if let Some(active) = gcc_entry
            .active
            .as_ref()
            .filter(|c| c.status.is_available())
        {
            ordered_gcc.push(active);
        }
        for cand in &gcc_entry.candidates {
            if cand.status.is_available()
                && !ordered_gcc.iter().any(|existing| {
                    FilePathKey::from_path(&existing.path) == FilePathKey::from_path(&cand.path)
                })
            {
                ordered_gcc.push(cand);
            }
        }
        for cand in ordered_gcc {
            raw_profiles.push(build_arm_gnu_profile_from_candidate(cand, include_shims));
        }
    }
    for (_, spec) in probed_keil_profiles {
        raw_profiles.push(spec);
    }
    assign_unique_profile_ids(&mut raw_profiles);
    report.compiler_profiles = raw_profiles;

    // Populate unified `host_tools` map across all 11 `HostToolKind` variants.
    populate_unified_host_tools(&mut report, config, &eco_scan, probed_ext_tools);

    report.keil_mdk = eco_scan.keil_mdk;
    report.st_ecosystem = eco_scan.st_ecosystem;
    report.cmsis_packs = eco_scan.cmsis_packs;
    report.ecosystem_scan_duration_ms = eco_scan.duration_ms;
    report.probed_unix_ms = current_unix_ms();
    report
}

/// Probes a single concrete tool path via `ProcessRunner` and validates tool identity & version.
pub async fn probe_single_tool(
    kind: ToolKind,
    path: PathBuf,
    source: ToolPathSource,
    _working_dir: PathBuf,
    timeout: Duration,
    cancel: CancelToken,
) -> ToolCandidate {
    probe_single_tool_isolated(kind, path, source, None, timeout, cancel).await
}

pub async fn probe_single_tool_isolated(
    kind: ToolKind,
    path: PathBuf,
    source: ToolPathSource,
    untrusted_workspace_root: Option<&Path>,
    timeout: Duration,
    cancel: CancelToken,
) -> ToolCandidate {
    let probe_cwd = isolated_tool_probe_working_dir();
    probe_single_tool_with_policy(
        kind,
        path,
        source,
        probe_cwd,
        untrusted_workspace_root,
        timeout,
        cancel,
    )
    .await
}

async fn probe_single_tool_with_policy(
    kind: ToolKind,
    path: PathBuf,
    source: ToolPathSource,
    isolated_probe_cwd: PathBuf,
    untrusted_workspace_root: Option<&Path>,
    timeout: Duration,
    cancel: CancelToken,
) -> ToolCandidate {
    let started = Instant::now();
    let display_path = normalize_display_path(&path);

    if cancel.is_cancelled() {
        return ToolCandidate {
            kind,
            path: display_path,
            source,
            status: ToolProbeStatus::Cancelled,
            version: None,
            version_line: None,
            raw_output_preview: String::new(),
            duration_ms: 0,
            extra_note: None,
            scripts_dir: None,
        };
    }

    if !path.is_absolute() {
        let detail = pinara_core::tr!(
            "core.tools.relative_path_rejected",
            path = display_path.display()
        );
        return ToolCandidate {
            kind,
            path: display_path.clone(),
            source,
            status: ToolProbeStatus::ExecutionFailed {
                path: display_path,
                detail,
            },
            version: None,
            version_line: None,
            raw_output_preview: String::new(),
            duration_ms: started.elapsed().as_millis() as u64,
            extra_note: None,
            scripts_dir: None,
        };
    }

    if let Some(untrusted_root) = untrusted_workspace_root
        && path_is_inside_dir(&display_path, untrusted_root)
    {
        let detail = pinara_core::tr!(
            "core.tools.untrusted_workspace_path_rejected",
            path = display_path.display()
        );
        return ToolCandidate {
            kind,
            path: display_path.clone(),
            source,
            status: ToolProbeStatus::ExecutionFailed {
                path: display_path,
                detail,
            },
            version: None,
            version_line: None,
            raw_output_preview: String::new(),
            duration_ms: started.elapsed().as_millis() as u64,
            extra_note: None,
            scripts_dir: None,
        };
    }

    match tokio::fs::metadata(&display_path).await {
        Ok(meta) => {
            if meta.is_dir() {
                return ToolCandidate {
                    kind,
                    path: display_path.clone(),
                    source,
                    status: ToolProbeStatus::NotAFile { path: display_path },
                    version: None,
                    version_line: None,
                    raw_output_preview: String::new(),
                    duration_ms: started.elapsed().as_millis() as u64,
                    extra_note: None,
                    scripts_dir: None,
                };
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return ToolCandidate {
                kind,
                path: display_path.clone(),
                source,
                status: ToolProbeStatus::NotFound { path: display_path },
                version: None,
                version_line: None,
                raw_output_preview: String::new(),
                duration_ms: started.elapsed().as_millis() as u64,
                extra_note: None,
                scripts_dir: None,
            };
        }
        Err(err) => {
            return ToolCandidate {
                kind,
                path: display_path.clone(),
                source,
                status: ToolProbeStatus::ExecutionFailed {
                    path: display_path,
                    detail: err.to_string(),
                },
                version: None,
                version_line: None,
                raw_output_preview: String::new(),
                duration_ms: started.elapsed().as_millis() as u64,
                extra_note: None,
                scripts_dir: None,
            };
        }
    }

    let safe_working_dir = if isolated_probe_cwd.is_dir() {
        isolated_probe_cwd
    } else {
        isolated_tool_probe_working_dir()
    };

    let task_id = TaskId(PROBE_TASK_COUNTER.fetch_add(1, Ordering::Relaxed));
    let req = ProcessRequest::new(task_id, display_path.as_os_str(), safe_working_dir)
        .args(kind.version_args().iter().copied())
        .timeout(Some(timeout))
        .output_limits(OutputLimits {
            max_stdout_bytes: MAX_TOOL_OUTPUT_BYTES,
            max_stderr_bytes: MAX_TOOL_OUTPUT_BYTES,
        });

    let runner = ProcessRunner::new();
    let res = runner.run(req, cancel, None).await;
    let combined = combine_output(&res.stdout_lossy(), &res.stderr_lossy());
    let raw_output_preview = truncate_preview(&combined, MAX_RAW_PREVIEW_CHARS);
    let duration_ms = res.duration_ms;

    match res.status {
        ProcessExitStatus::Exited(0) => match parse_tool_version(kind, &combined) {
            ToolVersionParseResult::Matched {
                version,
                version_line,
            } => {
                let (extra_note, scripts_dir) = inspect_tool_resources(kind, &display_path).await;
                ToolCandidate {
                    kind,
                    path: display_path,
                    source,
                    status: ToolProbeStatus::Available,
                    version: Some(version),
                    version_line: Some(version_line),
                    raw_output_preview,
                    duration_ms,
                    extra_note,
                    scripts_dir,
                }
            }
            ToolVersionParseResult::IdentityMismatch { first_line } => ToolCandidate {
                kind,
                path: display_path.clone(),
                source,
                status: ToolProbeStatus::WrongTool {
                    path: display_path,
                    expected: kind,
                    detected_summary: first_line,
                },
                version: None,
                version_line: None,
                raw_output_preview,
                duration_ms,
                extra_note: None,
                scripts_dir: None,
            },
        },
        ProcessExitStatus::Exited(code) => {
            let first_line = combined
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or(pinara_core::tr!("engine.tools.probe_no_output"));
            ToolCandidate {
                kind,
                path: display_path.clone(),
                source,
                status: ToolProbeStatus::ExecutionFailed {
                    path: display_path,
                    detail: pinara_core::tr!(
                        "engine.tools.probe_exit_code",
                        code = code,
                        first_line = first_line
                    ),
                },
                version: None,
                version_line: None,
                raw_output_preview,
                duration_ms,
                extra_note: None,
                scripts_dir: None,
            }
        }
        ProcessExitStatus::TimedOut => ToolCandidate {
            kind,
            path: display_path.clone(),
            source,
            status: ToolProbeStatus::TimedOut {
                path: display_path,
                timeout_ms: timeout.as_millis() as u64,
            },
            version: None,
            version_line: None,
            raw_output_preview,
            duration_ms,
            extra_note: None,
            scripts_dir: None,
        },
        ProcessExitStatus::Cancelled => ToolCandidate {
            kind,
            path: display_path,
            source,
            status: ToolProbeStatus::Cancelled,
            version: None,
            version_line: None,
            raw_output_preview,
            duration_ms,
            extra_note: None,
            scripts_dir: None,
        },
        ProcessExitStatus::SpawnFailed(msg) => ToolCandidate {
            kind,
            path: display_path.clone(),
            source,
            status: ToolProbeStatus::ExecutionFailed {
                path: display_path,
                detail: msg,
            },
            version: None,
            version_line: None,
            raw_output_preview,
            duration_ms,
            extra_note: None,
            scripts_dir: None,
        },
        ProcessExitStatus::Terminated => ToolCandidate {
            kind,
            path: display_path.clone(),
            source,
            status: ToolProbeStatus::ExecutionFailed {
                path: display_path,
                detail: pinara_core::tr!("engine.tools.probe_terminated").to_string(),
            },
            version: None,
            version_line: None,
            raw_output_preview,
            duration_ms,
            extra_note: None,
            scripts_dir: None,
        },
    }
}

/// Legacy compatibility helper returning a flat list of active probe results.
pub async fn probe_local_toolchains(working_dir: &Path) -> Vec<ToolCandidate> {
    let report = probe_toolchains(
        &UserToolsConfig::default(),
        ToolDiscoveryOptions::for_working_dir(working_dir.to_path_buf()),
        CancelToken::new(),
    )
    .await;
    ToolKind::ALL
        .iter()
        .map(|&kind| {
            report
                .entry(kind)
                .and_then(|e| e.active.clone())
                .unwrap_or_else(|| ToolCandidate {
                    kind,
                    path: PathBuf::from(kind.executable_name()),
                    source: ToolPathSource::PathEnv,
                    status: ToolProbeStatus::Missing,
                    version: None,
                    version_line: None,
                    raw_output_preview: String::new(),
                    duration_ms: 0,
                    extra_note: None,
                    scripts_dir: None,
                })
        })
        .collect()
}

fn select_active_candidate(
    configured_path: Option<&Path>,
    candidates: &[ToolCandidate],
) -> Option<ToolCandidate> {
    if let Some(cfg_path) = configured_path {
        let cfg_key = FilePathKey::from_path(cfg_path);
        if let Some(found) = candidates
            .iter()
            .find(|c| FilePathKey::from_path(&c.path) == cfg_key)
        {
            return Some(found.clone());
        }
        return candidates
            .iter()
            .find(|c| c.source == ToolPathSource::ConfiguredManual)
            .cloned();
    }

    candidates.iter().find(|c| c.status.is_available()).cloned()
}

fn discover_all_candidate_seeds(
    config: &UserToolsConfig,
    options: &ToolDiscoveryOptions,
    untrusted_workspace_root: Option<&Path>,
    cancel: &CancelToken,
) -> Vec<CandidateSeed> {
    let is_trusted_abs_dir = |dir: &Path| -> bool {
        dir.is_absolute() && !untrusted_workspace_root.is_some_and(|u| path_is_inside_dir(dir, u))
    };

    let path_env = options
        .search_path_env
        .clone()
        .or_else(|| std::env::var_os("PATH"));
    let path_dirs: Vec<PathBuf> = path_env
        .as_deref()
        .map(|raw| {
            std::env::split_paths(raw)
                .filter(|d| is_trusted_abs_dir(d))
                .collect()
        })
        .unwrap_or_default();

    let mut extra_dirs: Vec<PathBuf> = config
        .extra_search_dirs
        .iter()
        .chain(options.extra_search_dirs.iter())
        .filter(|d| is_trusted_abs_dir(d))
        .cloned()
        .collect();
    extra_dirs.dedup_by(|a, b| FilePathKey::from_path(a) == FilePathKey::from_path(b));

    let common_dirs: Vec<PathBuf> = if options.include_system_common_dirs {
        collect_common_windows_search_dirs(cancel)
            .into_iter()
            .filter(|d| is_trusted_abs_dir(d))
            .collect()
    } else {
        Vec::new()
    };

    let mut seeds = Vec::new();
    let mut order = 0usize;

    for &kind in ToolKind::ALL {
        if cancel.is_cancelled() {
            break;
        }
        let mut seen: HashSet<FilePathKey> = HashSet::new();
        let file_names = candidate_file_names(kind, options.include_cmd_shims);

        // 1. Explicit manual configuration ALWAYS comes first (even if missing/invalid).
        if let Some(cfg_path) = config.configured_path(kind) {
            let norm = normalize_display_path(cfg_path);
            let key = FilePathKey::from_path(&norm);
            if seen.insert(key) {
                seeds.push(CandidateSeed {
                    kind,
                    path: if cfg_path.is_absolute() {
                        norm
                    } else {
                        cfg_path.to_path_buf()
                    },
                    source: ToolPathSource::ConfiguredManual,
                    order,
                });
                order += 1;
            }
        }

        // 1b. For `ArmGcc`, also include user-added `manual_compiler_paths` roots or executables.
        if kind == ToolKind::ArmGcc {
            for manual in &config.manual_compiler_paths {
                if !is_trusted_abs_dir(manual) {
                    continue;
                }
                if manual.is_file() {
                    let fname = manual
                        .file_name()
                        .map(|n| n.to_string_lossy().to_ascii_lowercase())
                        .unwrap_or_default();
                    if fname.contains("arm-none-eabi-gcc") {
                        let norm = normalize_display_path(manual);
                        if seen.insert(FilePathKey::from_path(&norm)) {
                            seeds.push(CandidateSeed {
                                kind,
                                path: norm,
                                source: ToolPathSource::ConfiguredManual,
                                order,
                            });
                            order += 1;
                        }
                    }
                } else if manual.is_dir() {
                    for expanded in expand_toolchain_dir(manual) {
                        push_matching_in_dir(
                            &expanded,
                            &file_names,
                            kind,
                            ToolPathSource::ConfiguredManual,
                            &mut seen,
                            &mut seeds,
                            &mut order,
                        );
                    }
                }
            }
        }

        // 2. All matching binaries on PATH (preserves multi-version discovery).
        for dir in &path_dirs {
            if cancel.is_cancelled() {
                break;
            }
            push_matching_in_dir(
                dir,
                &file_names,
                kind,
                ToolPathSource::PathEnv,
                &mut seen,
                &mut seeds,
                &mut order,
            );
        }

        // 3. Extra search directories (direct, /bin, and 1-level subdirs/bin).
        for extra in &extra_dirs {
            if cancel.is_cancelled() {
                break;
            }
            for expanded in expand_toolchain_dir(extra) {
                push_matching_in_dir(
                    &expanded,
                    &file_names,
                    kind,
                    ToolPathSource::ExtraSearchDir,
                    &mut seen,
                    &mut seeds,
                    &mut order,
                );
            }
        }

        // 4. Common Windows installation directories.
        for common in &common_dirs {
            if cancel.is_cancelled() {
                break;
            }
            push_matching_in_dir(
                common,
                &file_names,
                kind,
                ToolPathSource::CommonInstallDir,
                &mut seen,
                &mut seeds,
                &mut order,
            );
        }
    }

    seeds
}

fn candidate_file_names(kind: ToolKind, include_cmd_shims: bool) -> Vec<String> {
    let mut names = vec![kind.executable_name().to_string()];
    if include_cmd_shims {
        names.push(format!("{}.cmd", kind.id()));
    }
    names
}

fn push_matching_in_dir(
    dir: &Path,
    file_names: &[String],
    kind: ToolKind,
    source: ToolPathSource,
    seen: &mut HashSet<FilePathKey>,
    seeds: &mut Vec<CandidateSeed>,
    order: &mut usize,
) {
    if !dir.is_dir() {
        return;
    }
    for name in file_names {
        let candidate = dir.join(name);
        if candidate.is_file() {
            let norm = normalize_display_path(&candidate);
            let key = FilePathKey::from_path(&norm);
            if seen.insert(key) {
                seeds.push(CandidateSeed {
                    kind,
                    path: norm,
                    source,
                    order: *order,
                });
                *order += 1;
            }
        }
    }
}

fn expand_toolchain_dir(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if !dir.is_dir() {
        return out;
    }
    out.push(dir.to_path_buf());
    let bin = dir.join("bin");
    if bin.is_dir() {
        out.push(bin);
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten().take(48) {
            let sub = entry.path();
            if sub.is_dir() {
                let sub_bin = sub.join("bin");
                if sub_bin.is_dir() {
                    out.push(sub_bin);
                } else {
                    out.push(sub);
                }
            }
        }
    }
    out
}

fn collect_common_windows_search_dirs(cancel: &CancelToken) -> Vec<PathBuf> {
    let mut dirs_found = Vec::new();
    let mut seen: HashSet<FilePathKey> = HashSet::new();

    let mut push_if_dir = |p: PathBuf| {
        if p.is_dir() {
            let norm = normalize_display_path(&p);
            if seen.insert(FilePathKey::from_path(&norm)) {
                dirs_found.push(norm);
            }
        }
    };

    let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from);
    let program_files_x86 = std::env::var_os("ProgramFiles(x86)").map(PathBuf::from);
    let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);

    for pf in [program_files.as_deref(), program_files_x86.as_deref()]
        .into_iter()
        .flatten()
    {
        if cancel.is_cancelled() {
            return dirs_found;
        }
        push_if_dir(pf.join("CMake").join("bin"));
        push_if_dir(pf.join("Ninja"));
        push_if_dir(pf.join("LLVM").join("bin"));
        push_if_dir(pf.join("OpenOCD").join("bin"));

        // Arm GNU Toolchain installations (e.g. `Arm GNU Toolchain arm-none-eabi\13.3 rel1\bin`)
        if let Ok(entries) = std::fs::read_dir(pf) {
            for entry in entries.flatten().take(128) {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if name.contains("arm gnu toolchain") || name.contains("gnu arm") {
                    for expanded in expand_toolchain_dir(&entry.path()) {
                        push_if_dir(expanded);
                    }
                }
            }
        }

        // Visual Studio bundled LLVM clangd
        let vs_root = pf.join("Microsoft Visual Studio");
        if vs_root.is_dir()
            && let Ok(years) = std::fs::read_dir(&vs_root)
        {
            for year in years.flatten().take(8) {
                if let Ok(editions) = std::fs::read_dir(year.path()) {
                    for ed in editions.flatten().take(8) {
                        push_if_dir(
                            ed.path()
                                .join("VC")
                                .join("Tools")
                                .join("Llvm")
                                .join("x64")
                                .join("bin"),
                        );
                        push_if_dir(ed.path().join("VC").join("Tools").join("Llvm").join("bin"));
                    }
                }
            }
        }
    }

    // WinGet Links and xPack/LLVM/Ninja/OpenOCD packages
    if let Some(lad) = local_app_data.as_deref() {
        push_if_dir(lad.join("Programs").join("LLVM").join("bin"));
        push_if_dir(lad.join("Microsoft").join("WinGet").join("Links"));
        let winget_pkgs = lad.join("Microsoft").join("WinGet").join("Packages");
        if winget_pkgs.is_dir()
            && let Ok(pkgs) = std::fs::read_dir(&winget_pkgs)
        {
            for pkg in pkgs.flatten().take(128) {
                if cancel.is_cancelled() {
                    return dirs_found;
                }
                let pkg_name = pkg.file_name().to_string_lossy().to_ascii_lowercase();
                let relevant = ["openocd", "ninja", "cmake", "llvm", "arm", "xpack"]
                    .iter()
                    .any(|kw| pkg_name.contains(kw));
                if relevant {
                    for expanded in expand_toolchain_dir(&pkg.path()) {
                        push_if_dir(expanded);
                    }
                }
            }
        }
    }

    // STM32CubeCLT & common user Toolchains folders
    let st_root = PathBuf::from(r"C:\ST");
    if st_root.is_dir()
        && let Ok(entries) = std::fs::read_dir(&st_root)
    {
        for entry in entries.flatten().take(16) {
            let base = entry.path();
            push_if_dir(base.join("CMake").join("bin"));
            push_if_dir(base.join("Ninja").join("bin"));
            push_if_dir(base.join("GNU-tools-for-STM32").join("bin"));
        }
    }

    if let Some(home) = dirs::home_dir() {
        push_if_dir(home.join("scoop").join("shims"));
    }
    push_if_dir(PathBuf::from(r"C:\ProgramData\chocolatey\bin"));

    for drive_root in [
        PathBuf::from(r"C:\Toolchains"),
        PathBuf::from(r"E:\Toolchains"),
    ] {
        if drive_root.is_dir() {
            for expanded in expand_toolchain_dir(&drive_root) {
                push_if_dir(expanded);
            }
        }
    }

    dirs_found
}

/// Returns true only when `dir` is an existing directory containing OpenOCD `target/` or `interface/` scripts.
pub fn is_valid_openocd_scripts_dir(dir: &Path) -> bool {
    dir.is_dir() && (dir.join("target").is_dir() || dir.join("interface").is_dir())
}

/// Synchronously locates the OpenOCD `scripts` directory paired with `exe_path` (for `-s <scripts_dir>`).
/// Only accepts directories that actually contain `target/` or `interface/` script trees.
pub fn resolve_openocd_scripts_dir_sync(exe_path: &Path) -> Option<PathBuf> {
    for dir in candidate_openocd_scripts_dirs(exe_path) {
        if is_valid_openocd_scripts_dir(&dir) {
            return Some(normalize_display_path(&dir));
        }
    }
    // If `exe_path` is a bare command name (e.g. `"openocd"`), resolve it against `PATH` first.
    if exe_path.parent().is_none_or(|p| p.as_os_str().is_empty())
        && let Some(path_var) = std::env::var_os("PATH")
    {
        for entry in std::env::split_paths(&path_var) {
            for name in [
                exe_path.as_os_str().to_os_string(),
                std::ffi::OsString::from(ToolKind::OpenOcd.executable_name()),
            ] {
                let candidate = entry.join(name);
                if candidate.is_file() {
                    for dir in candidate_openocd_scripts_dirs(&candidate) {
                        if is_valid_openocd_scripts_dir(&dir) {
                            return Some(normalize_display_path(&dir));
                        }
                    }
                }
            }
        }
    }
    None
}

/// Resolves and validates the `-s <scripts_dir>` search directory list with identical precedence
/// across Flash, explicit Probe Check, and GDB Debug:
/// 1. Explicit `bound_scripts_dir` on the request (must be a valid OpenOCD scripts root; never
///    overridden or polluted by an adjacent scripts directory next to `openocd_executable`);
/// 2. Explicit `extra_search_dirs` (first entry must be a valid OpenOCD scripts root when
///    `bound_scripts_dir` is absent);
/// 3. Adjacent scripts directory inferred from `openocd_executable` ONLY when no explicit directory
///    was bound.
///
/// Fails if no valid OpenOCD scripts directory exists so OpenOCD never enters ambient path fallback.
pub fn resolve_bound_openocd_search_dirs(
    openocd_executable: &Path,
    bound_scripts_dir: Option<&Path>,
    extra_search_dirs: &[PathBuf],
) -> Result<Vec<PathBuf>, String> {
    if let Some(bound) = bound_scripts_dir {
        if !is_valid_openocd_scripts_dir(bound) {
            return Err(pinara_core::tr!(
                "engine.flash.openocd_missing_scripts_dir",
                path = bound.display()
            ));
        }
        let normalized_bound = normalize_display_path(bound);
        let mut normalized_extra = Vec::with_capacity(extra_search_dirs.len());
        for extra in extra_search_dirs {
            if !extra.is_dir() {
                return Err(pinara_core::tr!(
                    "engine.flash.openocd_missing_scripts_dir",
                    path = extra.display()
                ));
            }
            normalized_extra.push(normalize_display_path(extra));
        }
        return Ok(pinara_core::merge_openocd_search_dirs(
            Some(&normalized_bound),
            &normalized_extra,
        ));
    }

    if !extra_search_dirs.is_empty() {
        if !is_valid_openocd_scripts_dir(&extra_search_dirs[0]) {
            return Err(pinara_core::tr!(
                "engine.flash.openocd_missing_scripts_dir",
                path = extra_search_dirs[0].display()
            ));
        }
        let mut normalized_extra = Vec::with_capacity(extra_search_dirs.len());
        for extra in extra_search_dirs {
            if !extra.is_dir() {
                return Err(pinara_core::tr!(
                    "engine.flash.openocd_missing_scripts_dir",
                    path = extra.display()
                ));
            }
            normalized_extra.push(normalize_display_path(extra));
        }
        return Ok(pinara_core::merge_openocd_search_dirs(
            None,
            &normalized_extra,
        ));
    }

    if let Some(auto_dir) = resolve_openocd_scripts_dir_sync(openocd_executable) {
        return Ok(vec![auto_dir]);
    }

    Err(pinara_core::tr!(
        "engine.flash.openocd_missing_scripts_dir",
        path = openocd_executable.display()
    ))
}

async fn inspect_tool_resources(
    kind: ToolKind,
    exe_path: &Path,
) -> (Option<String>, Option<PathBuf>) {
    if kind != ToolKind::OpenOcd {
        return (None, None);
    }

    let exe = exe_path.to_path_buf();
    let scripts_dir = tokio::task::spawn_blocking(move || resolve_openocd_scripts_dir_sync(&exe))
        .await
        .ok()
        .flatten();

    match scripts_dir {
        Some(dir) => (
            Some(pinara_core::tr!(
                "engine.tools.openocd_scripts_dir",
                path = dir.display()
            )),
            Some(dir),
        ),
        None => (
            Some(pinara_core::tr!("engine.tools.openocd_scripts_not_found").to_string()),
            None,
        ),
    }
}

fn discover_device_backend_seeds(
    config: &UserToolsConfig,
    options: &ToolDiscoveryOptions,
    cancel: &CancelToken,
) -> BTreeMap<DeviceBackendToolKind, Vec<(PathBuf, ToolPathSource)>> {
    let path_env = options
        .search_path_env
        .clone()
        .or_else(|| std::env::var_os("PATH"));
    let path_dirs: Vec<PathBuf> = path_env
        .as_deref()
        .map(|raw| std::env::split_paths(raw).collect())
        .unwrap_or_default();

    let mut extra_dirs = config.extra_search_dirs.clone();
    extra_dirs.extend(options.extra_search_dirs.iter().cloned());

    let common_dirs = if options.include_system_common_dirs {
        collect_common_device_backend_dirs(cancel)
    } else {
        Vec::new()
    };

    let mut out = BTreeMap::new();
    for &kind in DeviceBackendToolKind::ALL {
        if cancel.is_cancelled() {
            break;
        }
        let mut names = vec![kind.executable_name().to_string()];
        if options.include_cmd_shims {
            names.push(format!("{}.cmd", kind.id()));
        }
        let mut seen = HashSet::new();
        let mut found = Vec::new();
        let mut scan_dir = |dir: &Path, source: ToolPathSource| {
            if !dir.is_dir() {
                return;
            }
            for name in &names {
                let cand = dir.join(name);
                if cand.is_file() {
                    let norm = normalize_display_path(&cand);
                    if seen.insert(FilePathKey::from_path(&norm)) {
                        found.push((norm, source));
                    }
                }
            }
        };

        for extra in &extra_dirs {
            for exp in expand_toolchain_dir(extra) {
                scan_dir(&exp, ToolPathSource::ExtraSearchDir);
            }
        }
        for common in &common_dirs {
            scan_dir(common, ToolPathSource::CommonInstallDir);
        }
        for dir in &path_dirs {
            scan_dir(dir, ToolPathSource::PathEnv);
        }
        if !found.is_empty() {
            out.insert(kind, found);
        }
    }
    out
}

fn collect_common_device_backend_dirs(cancel: &CancelToken) -> Vec<PathBuf> {
    let mut dirs_found = Vec::new();
    let mut seen = HashSet::new();
    let mut push_if_dir = |p: PathBuf| {
        if p.is_dir() {
            let norm = normalize_display_path(&p);
            if seen.insert(FilePathKey::from_path(&norm)) {
                dirs_found.push(norm);
            }
        }
    };

    for root in [r"C:\STM32Cube", r"D:\STM32Cube", r"E:\STM32Cube"] {
        push_if_dir(PathBuf::from(root).join("STM32CubeProgrammer").join("bin"));
    }

    for pf in [
        std::env::var_os("ProgramFiles").map(PathBuf::from),
        std::env::var_os("ProgramFiles(x86)").map(PathBuf::from),
    ]
    .into_iter()
    .flatten()
    {
        if cancel.is_cancelled() {
            return dirs_found;
        }
        push_if_dir(
            pf.join("STMicroelectronics")
                .join("STM32Cube")
                .join("STM32CubeProgrammer")
                .join("bin"),
        );
    }

    let st_root = PathBuf::from(r"C:\ST");
    if st_root.is_dir()
        && let Ok(entries) = std::fs::read_dir(&st_root)
    {
        for entry in entries.flatten().take(16) {
            push_if_dir(entry.path().join("STM32CubeProgrammer").join("bin"));
        }
    }

    for py_parent in [
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .map(|p| p.join("Programs").join("Python")),
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .map(|p| p.join("Python")),
    ]
    .into_iter()
    .flatten()
    {
        if py_parent.is_dir()
            && let Ok(entries) = std::fs::read_dir(&py_parent)
        {
            for entry in entries.flatten().take(16) {
                push_if_dir(entry.path().join("Scripts"));
            }
        }
    }

    dirs_found
}

fn normalize_display_path(path: &Path) -> PathBuf {
    if !path.is_absolute() {
        return strip_windows_verbatim_prefix(path);
    }
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    strip_windows_verbatim_prefix(&canonical)
}

fn combine_output(stdout: &str, stderr: &str) -> String {
    match (stdout.trim().is_empty(), stderr.trim().is_empty()) {
        (true, true) => String::new(),
        (false, true) => stdout.to_string(),
        (true, false) => stderr.to_string(),
        (false, false) => format!("{stdout}\n{stderr}"),
    }
}

fn truncate_preview(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let prefix: String = trimmed.chars().take(max_chars).collect();
    format!("{prefix}…")
}

fn build_arm_gnu_profile_from_candidate(
    cand: &ToolCandidate,
    include_cmd_shims: bool,
) -> CompilerProfileSpec {
    let compiler_c = cand.path.clone();
    let root_dir = infer_compiler_root_from_exe(&compiler_c);
    let bin_dir = compiler_c.parent().unwrap_or(&root_dir);
    let compiler_cxx = find_companion_binary(bin_dir, "arm-none-eabi-g++", include_cmd_shims);
    let assembler = find_companion_binary(bin_dir, "arm-none-eabi-as", include_cmd_shims)
        .unwrap_or_else(|| compiler_c.clone());
    let linker = find_companion_binary(bin_dir, "arm-none-eabi-ld", include_cmd_shims)
        .unwrap_or_else(|| compiler_c.clone());
    let objcopy = find_companion_binary(bin_dir, "arm-none-eabi-objcopy", include_cmd_shims);
    let mut system_include_dirs = Vec::new();
    let target_inc = root_dir.join("arm-none-eabi").join("include");
    if target_inc.is_dir() {
        system_include_dirs.push(normalize_display_path(&target_inc));
    }
    let detected_version = cand
        .version
        .clone()
        .unwrap_or_else(|| "unknown".to_string());
    CompilerProfileSpec {
        profile_id: CompilerFamily::ArmGnu.build_local_profile_id(&detected_version, &compiler_c),
        family: CompilerFamily::ArmGnu,
        root_dir,
        compiler_c,
        compiler_cxx,
        assembler,
        linker,
        objcopy_or_fromelf: objcopy,
        detected_version,
        raw_version_line: cand.version_line.clone().unwrap_or_default(),
        system_include_dirs,
        source: cand.source,
    }
}

#[allow(clippy::too_many_arguments)]
async fn probe_keil_compiler_profile(
    family: CompilerFamily,
    exe_path: PathBuf,
    root_dir: PathBuf,
    source: ToolPathSource,
    isolated_probe_cwd: PathBuf,
    untrusted_workspace_root: Option<&Path>,
    timeout: Duration,
    include_cmd_shims: bool,
    cancel: CancelToken,
) -> Option<CompilerProfileSpec> {
    if cancel.is_cancelled()
        || !exe_path.is_absolute()
        || untrusted_workspace_root.is_some_and(|u| path_is_inside_dir(&exe_path, u))
        || !exe_path.is_file()
    {
        return None;
    }
    let safe_wd = if isolated_probe_cwd.is_dir() {
        isolated_probe_cwd
    } else {
        isolated_tool_probe_working_dir()
    };
    let version_arg = match family {
        CompilerFamily::KeilAc5 => "--vsn",
        _ => "--version",
    };
    let task_id = TaskId(PROBE_TASK_COUNTER.fetch_add(1, Ordering::Relaxed));
    let req = ProcessRequest::new(task_id, exe_path.as_os_str(), safe_wd)
        .args([version_arg])
        .timeout(Some(timeout))
        .output_limits(OutputLimits {
            max_stdout_bytes: MAX_TOOL_OUTPUT_BYTES,
            max_stderr_bytes: MAX_TOOL_OUTPUT_BYTES,
        });
    let res = ProcessRunner::new().run(req, cancel, None).await;
    let combined = combine_output(&res.stdout_lossy(), &res.stderr_lossy());

    // `armclang --version` exits 0; some standalone `armcc --vsn` builds exit 0 or 1 after banner.
    let exit_acceptable = matches!(res.status, ProcessExitStatus::Exited(0 | 1));
    if !exit_acceptable {
        return None;
    }
    let ToolVersionParseResult::Matched {
        version,
        version_line,
    } = parse_compiler_version_output(family, &combined)
    else {
        return None;
    };

    let bin_dir = exe_path.parent().unwrap_or(&root_dir);
    let assembler = find_companion_binary(bin_dir, "armasm", include_cmd_shims)
        .unwrap_or_else(|| exe_path.clone());
    let linker = find_companion_binary(bin_dir, "armlink", include_cmd_shims)
        .unwrap_or_else(|| exe_path.clone());
    let fromelf = find_companion_binary(bin_dir, "fromelf", include_cmd_shims);
    let mut system_include_dirs = Vec::new();
    let inc = root_dir.join("include");
    if inc.is_dir() {
        system_include_dirs.push(normalize_display_path(&inc));
    }

    Some(CompilerProfileSpec {
        profile_id: family.build_local_profile_id(&version, &exe_path),
        family,
        root_dir,
        compiler_c: exe_path.clone(),
        compiler_cxx: Some(exe_path),
        assembler,
        linker,
        objcopy_or_fromelf: fromelf,
        detected_version: version,
        raw_version_line: version_line,
        system_include_dirs,
        source,
    })
}

fn assign_unique_profile_ids(profiles: &mut [CompilerProfileSpec]) {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for spec in profiles.iter_mut() {
        let base = spec.profile_id.clone();
        let entry = counts.entry(base.clone()).or_insert(0);
        *entry += 1;
        if *entry > 1 {
            spec.profile_id = format!("{base}-{}", *entry);
        }
    }
}

fn discover_extended_cli_host_seeds(
    config: &UserToolsConfig,
    options: &ToolDiscoveryOptions,
    eco: &LocalEcosystemScanResult,
    untrusted_workspace_root: Option<&Path>,
    cancel: &CancelToken,
) -> Vec<(HostToolKind, PathBuf, ToolPathSource)> {
    let is_trusted_abs = |p: &Path| -> bool {
        p.is_absolute() && !untrusted_workspace_root.is_some_and(|u| path_is_inside_dir(p, u))
    };

    let path_env = options
        .search_path_env
        .clone()
        .or_else(|| std::env::var_os("PATH"));
    let path_dirs: Vec<PathBuf> = path_env
        .as_deref()
        .map(|raw| {
            std::env::split_paths(raw)
                .filter(|d| is_trusted_abs(d))
                .collect()
        })
        .unwrap_or_default();

    let extra_dirs: Vec<PathBuf> = config
        .extra_search_dirs
        .iter()
        .chain(options.extra_search_dirs.iter())
        .filter(|d| is_trusted_abs(d))
        .cloned()
        .collect();

    let mut out = Vec::new();

    let backend_seeds = discover_device_backend_seeds(config, options, cancel);
    for kind in [
        HostToolKind::GnuMake,
        HostToolKind::PyOcd,
        HostToolKind::Stm32CubeProgrammerCli,
    ] {
        if cancel.is_cancelled() {
            break;
        }
        if let Some(manual) = config.configured_host_tool_path(kind) {
            if is_trusted_abs(manual) {
                out.push((
                    kind,
                    normalize_display_path(manual),
                    ToolPathSource::ConfiguredManual,
                ));
            }
            continue;
        }
        let backend_kind = match kind {
            HostToolKind::PyOcd => Some(DeviceBackendToolKind::PyOcd),
            HostToolKind::Stm32CubeProgrammerCli => {
                Some(DeviceBackendToolKind::Stm32CubeProgrammerCli)
            }
            _ => None,
        };
        if let Some(backend_kind) = backend_kind {
            if kind == HostToolKind::Stm32CubeProgrammerCli
                && let Some(cli) = &eco.st_ecosystem.cube_programmer_cli
                && is_trusted_abs(&cli.executable)
            {
                out.push((
                    kind,
                    cli.executable.clone(),
                    ToolPathSource::CommonInstallDir,
                ));
            }
            if let Some(seeds) = backend_seeds.get(&backend_kind) {
                for (path, source) in seeds {
                    if is_trusted_abs(path)
                        && !out.iter().any(|(existing_kind, existing, _)| {
                            *existing_kind == kind
                                && FilePathKey::from_path(existing) == FilePathKey::from_path(path)
                        })
                    {
                        out.push((kind, path.clone(), *source));
                    }
                }
            }
            continue;
        }
        let find_make = |dir: &Path| {
            find_companion_binary(dir, "make", options.include_cmd_shims).or_else(|| {
                #[cfg(windows)]
                {
                    find_companion_binary(dir, "mingw32-make", options.include_cmd_shims)
                }
                #[cfg(not(windows))]
                {
                    None
                }
            })
        };
        let mut found: Option<(PathBuf, ToolPathSource)> = None;
        for dir in &path_dirs {
            if let Some(p) = find_make(dir) {
                found = Some((p, ToolPathSource::PathEnv));
                break;
            }
        }
        if found.is_none() {
            for extra in &extra_dirs {
                for exp in expand_toolchain_dir(extra) {
                    if let Some(p) = find_make(&exp) {
                        found = Some((p, ToolPathSource::ExtraSearchDir));
                        break;
                    }
                }
                if found.is_some() {
                    break;
                }
            }
        }
        if let Some((path, src)) = found {
            out.push((kind, path, src));
        }
    }

    out
}

async fn probe_extended_cli_host_tool(
    kind: HostToolKind,
    path: PathBuf,
    source: ToolPathSource,
    isolated_probe_cwd: PathBuf,
    untrusted_workspace_root: Option<&Path>,
    timeout: Duration,
    cancel: CancelToken,
) -> HostToolDetection {
    if cancel.is_cancelled()
        || !path.is_absolute()
        || untrusted_workspace_root.is_some_and(|u| path_is_inside_dir(&path, u))
        || !path.is_file()
        || !kind.can_spawn_cli_version_probe()
    {
        return HostToolDetection {
            kind,
            path: Some(path),
            source: Some(source),
            available: false,
            version: None,
            scripts_dir: None,
            external_loaders_dir: None,
            detail: None,
        };
    }

    let safe_wd = if isolated_probe_cwd.is_dir() {
        isolated_probe_cwd
    } else {
        isolated_tool_probe_working_dir()
    };
    let task_id = TaskId(PROBE_TASK_COUNTER.fetch_add(1, Ordering::Relaxed));
    let req = ProcessRequest::new(task_id, path.as_os_str(), safe_wd)
        .args(kind.version_args().iter().copied())
        .timeout(Some(timeout))
        .output_limits(OutputLimits {
            max_stdout_bytes: MAX_TOOL_OUTPUT_BYTES,
            max_stderr_bytes: MAX_TOOL_OUTPUT_BYTES,
        });
    let res = ProcessRunner::new().run(req, cancel, None).await;
    let combined = combine_output(&res.stdout_lossy(), &res.stderr_lossy());
    if res.is_success()
        && let ToolVersionParseResult::Matched { version, .. } =
            parse_host_tool_version(kind, &combined)
    {
        return HostToolDetection {
            kind,
            path: Some(path),
            source: Some(source),
            available: true,
            version: Some(version),
            scripts_dir: None,
            external_loaders_dir: None,
            detail: None,
        };
    }

    // CubeProgrammer may exit successfully with an unrecognized version banner.
    let fallback_ok = kind == HostToolKind::Stm32CubeProgrammerCli && res.is_success();
    HostToolDetection {
        kind,
        path: Some(path),
        source: Some(source),
        available: fallback_ok,
        version: None,
        scripts_dir: None,
        external_loaders_dir: None,
        detail: (!res.is_success()).then(|| format!("{:?}", res.status)),
    }
}

fn populate_unified_host_tools(
    report: &mut ToolchainProbeReport,
    config: &UserToolsConfig,
    eco: &LocalEcosystemScanResult,
    mut probed_ext: BTreeMap<HostToolKind, HostToolDetection>,
) {
    for &host_kind in HostToolKind::ALL {
        if let Some(core_kind) = host_kind.to_tool_kind() {
            let det = match report
                .entries
                .get(&core_kind)
                .and_then(|e| e.active.as_ref())
            {
                Some(cand) => HostToolDetection {
                    kind: host_kind,
                    path: Some(cand.path.clone()),
                    source: Some(cand.source),
                    available: cand.status.is_available(),
                    version: cand.version.clone(),
                    scripts_dir: if host_kind == HostToolKind::OpenOcd {
                        report.openocd.as_ref().and_then(|o| o.scripts_dir.clone())
                    } else {
                        None
                    },
                    external_loaders_dir: None,
                    detail: cand.extra_note.clone(),
                },
                None => HostToolDetection::missing(host_kind),
            };
            report.host_tools.insert(host_kind, det);
            continue;
        }

        let det = match host_kind {
            HostToolKind::KeilUv4 => {
                if let Some(cfg_uv4) = config.configured_host_tool_path(HostToolKind::KeilUv4) {
                    let exists = cfg_uv4.is_file();
                    HostToolDetection {
                        kind: host_kind,
                        path: Some(normalize_display_path(cfg_uv4)),
                        source: Some(ToolPathSource::ConfiguredManual),
                        available: exists,
                        version: eco.keil_mdk.as_ref().and_then(|k| k.mdk_version.clone()),
                        scripts_dir: None,
                        external_loaders_dir: None,
                        detail: eco.keil_mdk.as_ref().map(|k| k.status.label().to_string()),
                    }
                } else if let Some(mdk) = &eco.keil_mdk
                    && let Some(uv4) = &mdk.uv4_executable
                {
                    HostToolDetection {
                        kind: host_kind,
                        path: Some(uv4.clone()),
                        source: Some(ToolPathSource::KeilToolsIni),
                        available: true,
                        version: mdk.mdk_version.clone(),
                        scripts_dir: None,
                        external_loaders_dir: None,
                        detail: Some(mdk.status.label().to_string()),
                    }
                } else {
                    HostToolDetection::missing(host_kind)
                }
            }
            HostToolKind::Stm32CubeMx => match &eco.st_ecosystem.cube_mx {
                Some(mx) => HostToolDetection {
                    kind: host_kind,
                    path: Some(mx.path.clone()),
                    source: Some(
                        if config
                            .configured_host_tool_path(HostToolKind::Stm32CubeMx)
                            .is_some()
                        {
                            ToolPathSource::ConfiguredManual
                        } else {
                            ToolPathSource::CommonInstallDir
                        },
                    ),
                    available: true,
                    version: mx.version_hint.clone(),
                    scripts_dir: None,
                    external_loaders_dir: None,
                    detail: None,
                },
                None => HostToolDetection::missing(host_kind),
            },
            HostToolKind::Stm32CubeProgrammerCli => {
                let mut d = probed_ext
                    .remove(&host_kind)
                    .unwrap_or_else(|| HostToolDetection::missing(host_kind));
                if let Some(cli) = &eco.st_ecosystem.cube_programmer_cli
                    && d.path.as_ref() == Some(&cli.executable)
                {
                    d.external_loaders_dir = cli.external_loaders_dir.clone();
                }
                if d.external_loaders_dir.is_none() {
                    d.external_loaders_dir = d
                        .path
                        .as_deref()
                        .and_then(Path::parent)
                        .map(|bin| bin.join("ExternalLoader"))
                        .filter(|dir| dir.is_dir());
                }
                d
            }
            HostToolKind::StLinkGdbServer => match &eco.st_ecosystem.stlink_gdbserver {
                Some(srv) => HostToolDetection {
                    kind: host_kind,
                    path: Some(srv.executable.clone()),
                    source: Some(ToolPathSource::CommonInstallDir),
                    available: true,
                    version: None,
                    scripts_dir: None,
                    external_loaders_dir: None,
                    detail: None,
                },
                None => HostToolDetection::missing(host_kind),
            },
            HostToolKind::GnuMake | HostToolKind::PyOcd => probed_ext
                .remove(&host_kind)
                .unwrap_or_else(|| HostToolDetection::missing(host_kind)),
            _ => HostToolDetection::missing(host_kind),
        };
        report.host_tools.insert(host_kind, det);
    }
    for (host_kind, kind) in [
        (
            HostToolKind::Stm32CubeProgrammerCli,
            DeviceBackendToolKind::Stm32CubeProgrammerCli,
        ),
        (HostToolKind::PyOcd, DeviceBackendToolKind::PyOcd),
    ] {
        let Some(detection) = report.host_tools.get(&host_kind) else {
            continue;
        };
        let (Some(path), Some(source)) = (&detection.path, detection.source) else {
            continue;
        };
        report.device_backend_tools.insert(
            kind,
            DeviceBackendToolCandidate {
                kind,
                executable: path.clone(),
                source,
                available: detection.available,
                version: detection.version.clone(),
                auxiliary_dir: detection.external_loaders_dir.clone(),
                error_detail: detection.detail.clone(),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_tools_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("pinara-tools-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp tools dir");
        dir
    }

    fn write_cmd_shim(dir: &Path, name: &str, body: &str) -> PathBuf {
        std::fs::create_dir_all(dir).expect("create shim dir");
        let path = dir.join(name);
        std::fs::write(&path, body).expect("write cmd shim");
        path
    }

    #[tokio::test]
    async fn discovers_multiple_versions_detects_missing_and_honors_manual_selection() {
        let root = unique_tools_dir("multi");
        let v1_dir = root.join("cmake_3_31");
        let v2_dir = root.join("cmake_4_4");
        let ninja_dir = root.join("ninja_bin");

        let cmake_v1 = write_cmd_shim(
            &v1_dir,
            "cmake.cmd",
            "@echo off\r\necho cmake version 3.31.4\r\n",
        );
        let cmake_v2 = write_cmd_shim(
            &v2_dir,
            "cmake.cmd",
            "@echo off\r\necho cmake version 4.4.2\r\n",
        );
        let _ninja = write_cmd_shim(&ninja_dir, "ninja.cmd", "@echo off\r\necho 1.13.2\r\n");

        let joined_path = std::env::join_paths([&v1_dir, &v2_dir, &ninja_dir]).unwrap();
        let opts = ToolDiscoveryOptions {
            working_dir: root.clone(),
            search_path_env: Some(joined_path.clone()),
            extra_search_dirs: Vec::new(),
            include_system_common_dirs: false,
            include_cmd_shims: true,
            timeout: Duration::from_secs(5),
            probe_epoch: 1,
        };

        // 1) Auto-discovery finds BOTH CMake versions, selects first on PATH, and marks missing tools cleanly.
        let auto_cfg = UserToolsConfig::default();
        let report = probe_toolchains(&auto_cfg, opts.clone(), CancelToken::new()).await;
        assert_eq!(report.probe_epoch, 1);

        let cmake_entry = report.entry(ToolKind::Cmake).expect("cmake entry");
        assert_eq!(cmake_entry.candidates.len(), 2);
        assert_eq!(cmake_entry.available_candidate_count(), 2);
        assert_eq!(
            cmake_entry
                .active
                .as_ref()
                .and_then(|c| c.version.as_deref()),
            Some("3.31.4")
        );
        assert_eq!(
            report.ready_tool_path(ToolKind::Cmake),
            Some(cmake_v1.as_path())
        );

        let ninja_entry = report.entry(ToolKind::Ninja).expect("ninja entry");
        assert!(ninja_entry.is_ready());
        assert_eq!(
            ninja_entry
                .active
                .as_ref()
                .and_then(|c| c.version.as_deref()),
            Some("1.13.2")
        );

        // Missing tools must never be faked as available
        assert!(
            report
                .entry(ToolKind::Clangd)
                .unwrap()
                .effective_status()
                .is_missing()
        );
        assert!(report.ready_tool_path(ToolKind::Clangd).is_none());

        // 2) Explicitly selecting v2 in UserToolsConfig switches active CMake to 4.4.2 and tracks version drift.
        let mut manual_cfg = UserToolsConfig::default();
        manual_cfg.set_tool_path(ToolKind::Cmake, Some(cmake_v2.clone()));
        manual_cfg.record_verified_version(
            ToolKind::Cmake,
            Some("4.0.0".to_string()),
            Some("cmake version 4.0.0".to_string()),
        );
        let manual_report = probe_toolchains(&manual_cfg, opts, CancelToken::new()).await;
        let cmake_manual = manual_report.entry(ToolKind::Cmake).unwrap();
        assert_eq!(
            cmake_manual
                .active
                .as_ref()
                .and_then(|c| c.version.as_deref()),
            Some("4.4.2")
        );
        assert_eq!(
            manual_report.ready_tool_path(ToolKind::Cmake),
            Some(cmake_v2.as_path())
        );
        assert_eq!(
            cmake_manual
                .version_drift
                .as_ref()
                .map(|d| (d.previous_version.as_str(), d.current_version.as_str())),
            Some(("4.0.0", "4.4.2"))
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn detects_not_found_directory_wrong_tool_nonzero_exit_and_timeout_errors() {
        let root = unique_tools_dir("errors");
        let missing_path = root.join("does_not_exist.exe");
        let dir_path = root.join("is_a_directory");
        std::fs::create_dir_all(&dir_path).unwrap();

        let wrong_tool_shim =
            write_cmd_shim(&root, "not_cmake.cmd", "@echo off\r\necho 1.13.2\r\n");
        let failing_shim = write_cmd_shim(
            &root,
            "broken_gcc.cmd",
            "@echo off\r\necho broken binary 1>&2\r\nexit /b 42\r\n",
        );
        let hanging_shim = write_cmd_shim(
            &root,
            "slow_openocd.cmd",
            "@echo off\r\npowershell.exe -NoProfile -Command \"Start-Sleep -Seconds 30\"\r\n",
        );

        let mut cfg = UserToolsConfig::default();
        cfg.set_tool_path(ToolKind::Cmake, Some(wrong_tool_shim.clone()));
        cfg.set_tool_path(ToolKind::Ninja, Some(missing_path.clone()));
        cfg.set_tool_path(ToolKind::ArmGcc, Some(failing_shim.clone()));
        cfg.set_tool_path(ToolKind::ArmGdb, Some(dir_path.clone()));
        cfg.set_tool_path(ToolKind::OpenOcd, Some(hanging_shim.clone()));

        let opts = ToolDiscoveryOptions {
            working_dir: root.clone(),
            search_path_env: Some(OsString::new()),
            extra_search_dirs: Vec::new(),
            include_system_common_dirs: false,
            include_cmd_shims: false,
            timeout: Duration::from_millis(800),
            probe_epoch: 7,
        };

        let started = Instant::now();
        let report = probe_toolchains(&cfg, opts, CancelToken::new()).await;
        assert!(
            started.elapsed() < Duration::from_secs(6),
            "hanging tool probe should time out promptly"
        );

        assert!(matches!(
            report.entry(ToolKind::Cmake).unwrap().effective_status(),
            ToolProbeStatus::WrongTool {
                expected: ToolKind::Cmake,
                ..
            }
        ));
        assert!(matches!(
            report.entry(ToolKind::Ninja).unwrap().effective_status(),
            ToolProbeStatus::NotFound { .. }
        ));
        assert!(matches!(
            report.entry(ToolKind::ArmGcc).unwrap().effective_status(),
            ToolProbeStatus::ExecutionFailed { .. }
        ));
        assert!(matches!(
            report.entry(ToolKind::ArmGdb).unwrap().effective_status(),
            ToolProbeStatus::NotAFile { .. }
        ));
        assert!(matches!(
            report.entry(ToolKind::OpenOcd).unwrap().effective_status(),
            ToolProbeStatus::TimedOut { .. }
        ));
        assert!(matches!(
            report.entry(ToolKind::Clangd).unwrap().effective_status(),
            ToolProbeStatus::Missing
        ));

        let counts = report.summary_counts();
        assert_eq!(counts.ready, 0);
        assert_eq!(counts.missing, 1);
        assert_eq!(counts.invalid, 5);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    #[ignore = "requires installed host toolchains; run explicitly for installation acceptance"]
    async fn probes_real_local_machine_toolchains_without_faking_missing_clangd() {
        let report = probe_toolchains(
            &UserToolsConfig::default(),
            ToolDiscoveryOptions::for_working_dir(std::env::current_dir().unwrap()),
            CancelToken::new(),
        )
        .await;

        // Verify summary consistency regardless of what happens to be installed
        let counts = report.summary_counts();
        assert_eq!(counts.total, 6);
        assert_eq!(counts.ready + counts.missing + counts.invalid, 6);

        // If a tool is marked ready, its reported path must exist and version must be non-empty
        for &kind in ToolKind::ALL {
            let entry = report.entry(kind).unwrap();
            if entry.is_ready() {
                let active = entry.active.as_ref().unwrap();
                assert!(
                    active.path.is_file(),
                    "ready tool path must exist: {:?}",
                    active.path
                );
                assert!(
                    active.version.as_deref().is_some_and(|v| !v.is_empty()),
                    "ready tool must report parsed version"
                );
            }
        }
        for family in [CompilerFamily::KeilAc5, CompilerFamily::KeilAc6] {
            assert!(
                report.compiler_profiles.iter().any(|p| p.family == family),
                "expected {family:?} profile probed on host"
            );
        }
        assert!(
            report
                .ready_host_tool_path(HostToolKind::Stm32CubeProgrammerCli)
                .is_some(),
            "expected STM32CubeProgrammer CLI ready on host"
        );
        println!(
            "[host-probe] profiles={} ecosystem_scan_ms={} packs={}",
            report
                .compiler_profiles
                .iter()
                .map(|p| format!("{}:{}", p.profile_id, p.detected_version))
                .collect::<Vec<_>>()
                .join(","),
            report.ecosystem_scan_duration_ms,
            report.cmsis_packs.total_pack_count(),
        );
    }

    #[tokio::test]
    async fn restricted_workspace_probing_isolates_cwd_and_spawns_zero_processes_in_workspace() {
        let root = unique_tools_dir("p1-1-restricted");
        let restricted_ws = root.join("restricted_workspace");
        let trusted_dir = root.join("trusted_host_tools");
        let trusted_mdk = trusted_dir.join("Keil_v5");
        let trusted_st = trusted_dir
            .join("STM32Cube")
            .join("STM32CubeProgrammer")
            .join("bin");
        std::fs::create_dir_all(&restricted_ws).unwrap();
        std::fs::create_dir_all(trusted_mdk.join("UV4")).unwrap();
        std::fs::create_dir_all(trusted_mdk.join("ARM").join("ARMCC").join("bin")).unwrap();
        std::fs::create_dir_all(trusted_mdk.join("ARM").join("ARMCLANG").join("bin")).unwrap();
        std::fs::create_dir_all(&trusted_st).unwrap();

        let restricted_log = root.join("restricted_spawned.log");
        let trusted_cwd_log = root.join("trusted_cwd_records.log");

        // Decoy shims inside the restricted workspace (must NEVER be spawned!)
        for decoy in [
            "cmake.cmd",
            "ninja.cmd",
            "arm-none-eabi-gcc.cmd",
            "armcc.cmd",
            "armclang.cmd",
            "STM32_Programmer_CLI.cmd",
        ] {
            write_cmd_shim(
                &restricted_ws,
                decoy,
                &format!(
                    "@echo off\r\necho SPAWNED_FROM_RESTRICTED>>\"{}\"\r\necho cmake version 9.9.9\r\n",
                    restricted_log.display()
                ),
            );
        }

        // Side-effect-free CWD recorder shims in trusted directories (zero DLLs created or used).
        let recorder_line = |tag: &str, banner: &str| -> String {
            format!(
                "@echo off\r\necho {tag}^|%CD%>>\"{}\"\r\necho {banner}\r\n",
                trusted_cwd_log.display()
            )
        };
        let trusted_cmake = write_cmd_shim(
            &trusted_dir,
            "cmake.cmd",
            &recorder_line("cmake", "cmake version 4.4.2"),
        );
        let _trusted_ninja =
            write_cmd_shim(&trusted_dir, "ninja.cmd", &recorder_line("ninja", "1.13.2"));
        let _trusted_gcc = write_cmd_shim(
            &trusted_dir,
            "arm-none-eabi-gcc.cmd",
            &recorder_line("gcc", "arm-none-eabi-gcc (GNU Arm) 14.2.1 20241119"),
        );
        write_cmd_shim(&trusted_mdk.join("UV4"), "UV4.cmd", "@echo off\r\n");
        write_cmd_shim(
            &trusted_mdk.join("ARM").join("ARMCC").join("bin"),
            "armcc.cmd",
            &recorder_line("ac5", "ARM C/C++ Compiler, 5.06 update 7 (build 960)"),
        );
        write_cmd_shim(
            &trusted_mdk.join("ARM").join("ARMCLANG").join("bin"),
            "armclang.cmd",
            &recorder_line("ac6", "Component: Arm Compiler for Embedded 6.22"),
        );
        write_cmd_shim(
            &trusted_st,
            "STM32_Programmer_CLI.cmd",
            &recorder_line("cubeprog", "STM32CubeProgrammer version: 2.21.0"),
        );

        let hostile_path = std::env::join_paths([
            Path::new("."),
            restricted_ws.as_path(),
            trusted_dir.as_path(),
        ])
        .unwrap();
        let opts = ToolDiscoveryOptions {
            working_dir: restricted_ws.clone(),
            search_path_env: Some(hostile_path),
            extra_search_dirs: vec![restricted_ws.clone()],
            include_system_common_dirs: false,
            include_cmd_shims: true,
            timeout: Duration::from_secs(5),
            probe_epoch: 1,
        };
        let cfg = UserToolsConfig {
            keil_mdk_root: Some(trusted_mdk.clone()),
            st_search_dirs: vec![restricted_ws.clone(), trusted_st.clone()],
            ..Default::default()
        };

        let report =
            probe_toolchains_isolated(&cfg, opts, Some(&restricted_ws), CancelToken::new()).await;

        assert!(report.entry(ToolKind::Cmake).unwrap().is_ready());
        assert_eq!(
            report.compiler_profiles.len(),
            3,
            "expected GNU + AC6 + AC5"
        );
        assert!(
            report
                .ready_host_tool_path(HostToolKind::Stm32CubeProgrammerCli)
                .is_some()
        );

        // Single-tool verification: relative path & path inside restricted_ws must both be rejected without spawning!
        let rel_cand = probe_single_tool_isolated(
            ToolKind::Cmake,
            PathBuf::from(r".\cmake.cmd"),
            ToolPathSource::ConfiguredManual,
            Some(&restricted_ws),
            Duration::from_secs(3),
            CancelToken::new(),
        )
        .await;
        assert!(!rel_cand.status.is_available());

        let restricted_cand = probe_single_tool_isolated(
            ToolKind::Cmake,
            restricted_ws.join("cmake.cmd"),
            ToolPathSource::ConfiguredManual,
            Some(&restricted_ws),
            Duration::from_secs(3),
            CancelToken::new(),
        )
        .await;
        assert!(!restricted_cand.status.is_available());

        // Single-tool verification on trusted path must also run in isolated probe cwd.
        let ok_cand = probe_single_tool_isolated(
            ToolKind::Cmake,
            trusted_cmake,
            ToolPathSource::ConfiguredManual,
            Some(&restricted_ws),
            Duration::from_secs(3),
            CancelToken::new(),
        )
        .await;
        assert!(ok_cand.status.is_available());

        assert!(
            !restricted_log.exists(),
            "zero processes may ever launch from restricted_workspace"
        );
        let expected_cwd_key = FilePathKey::from_path(&isolated_tool_probe_working_dir());
        let restricted_ws_key = FilePathKey::from_path(&restricted_ws);
        let recorded = std::fs::read_to_string(&trusted_cwd_log).expect("cwd recorder output");
        let lines: Vec<&str> = recorded.lines().filter(|l| !l.trim().is_empty()).collect();
        assert!(
            lines.len() >= 7,
            "expected cmake, ninja, gcc, ac5, ac6, cubeprog, and single-tool records, got: {lines:?}"
        );
        for tag in ["cmake|", "ninja|", "gcc|", "ac5|", "ac6|", "cubeprog|"] {
            assert!(
                lines.iter().any(|l| l.starts_with(tag)),
                "missing probe record for {tag} in {lines:?}"
            );
        }
        for line in lines {
            let (_, cwd_raw) = line.split_once('|').expect("tag|cwd line");
            let cwd_key = FilePathKey::from_path(Path::new(cwd_raw.trim()));
            assert_eq!(
                cwd_key, expected_cwd_key,
                "probe CWD must equal isolated_tool_probe_working_dir, got {cwd_raw}"
            );
            assert_ne!(cwd_key, restricted_ws_key);
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn same_version_gcc_suites_preserve_target_binding_across_reorder_and_report_missing_on_removal()
     {
        use pinara_core::{
            LocalProjectConfig, ProfileSelectionSource, resolve_target_toolchain_profile,
        };

        let root = unique_tools_dir("p2-1-stable-id");
        let gcc_a_bin = root.join("suite_a").join("bin");
        let gcc_b_bin = root.join("suite_b").join("bin");
        let banner = "@echo off\r\necho arm-none-eabi-gcc (Arm GNU Toolchain) 13.3.1 20240614\r\n";
        let gcc_a_exe = write_cmd_shim(&gcc_a_bin, "arm-none-eabi-gcc.cmd", banner);
        let gcc_b_exe = write_cmd_shim(&gcc_b_bin, "arm-none-eabi-gcc.cmd", banner);

        let probe_with_paths = |dirs: Vec<PathBuf>| async move {
            let joined = std::env::join_paths(dirs).unwrap();
            let opts = ToolDiscoveryOptions {
                working_dir: isolated_tool_probe_working_dir(),
                search_path_env: Some(joined),
                extra_search_dirs: Vec::new(),
                include_system_common_dirs: false,
                include_cmd_shims: true,
                timeout: Duration::from_secs(5),
                probe_epoch: 1,
            };
            probe_toolchains(&UserToolsConfig::default(), opts, CancelToken::new()).await
        };

        // 1. Discover with `[A, B]` and bind Target `app.elf` to Installation A.
        let rep_ab = probe_with_paths(vec![gcc_a_bin.clone(), gcc_b_bin.clone()]).await;
        assert_eq!(rep_ab.compiler_profiles.len(), 2);
        let prof_a = rep_ab
            .compiler_profiles
            .iter()
            .find(|p| FilePathKey::from_path(&p.compiler_c) == FilePathKey::from_path(&gcc_a_exe))
            .expect("profile A")
            .clone();
        let prof_b = rep_ab
            .compiler_profiles
            .iter()
            .find(|p| FilePathKey::from_path(&p.compiler_c) == FilePathKey::from_path(&gcc_b_exe))
            .expect("profile B")
            .clone();
        assert_ne!(prof_a.profile_id, prof_b.profile_id);

        let mut local_cfg = LocalProjectConfig::default();
        local_cfg.set_profile_for_target(Some("app.elf"), Some(prof_a.profile_id.clone()));

        // 2. Swap PATH order to `[B, A]`: IDs must remain stable and Target `app.elf` must stay on A!
        let rep_ba = probe_with_paths(vec![gcc_b_bin.clone(), gcc_a_bin.clone()]).await;
        let sel_ba = resolve_target_toolchain_profile(
            Some("app.elf"),
            None,
            &BTreeMap::new(),
            None,
            CompilerFamily::ArmGnu,
            Some(&local_cfg),
            &BTreeMap::new(),
            &rep_ba.compiler_profiles,
            None,
        );
        assert_eq!(
            sel_ba.selection_source,
            ProfileSelectionSource::LocalTargetOverride
        );
        assert_eq!(
            FilePathKey::from_path(&sel_ba.resolved_profile.as_ref().unwrap().compiler_c),
            FilePathKey::from_path(&gcc_a_exe)
        );

        // 3. Remove sibling B (`[A]` only): Target `app.elf` still resolves to A.
        let rep_only_a = probe_with_paths(vec![gcc_a_bin.clone()]).await;
        let sel_only_a = resolve_target_toolchain_profile(
            Some("app.elf"),
            None,
            &BTreeMap::new(),
            None,
            CompilerFamily::ArmGnu,
            Some(&local_cfg),
            &BTreeMap::new(),
            &rep_only_a.compiler_profiles,
            None,
        );
        assert_eq!(
            FilePathKey::from_path(&sel_only_a.resolved_profile.as_ref().unwrap().compiler_c),
            FilePathKey::from_path(&gcc_a_exe)
        );

        // 4. Remove original bound installation A while same-version B remains (`[B]` only):
        // must NOT switch to B; must report missing explicitly!
        std::fs::remove_file(&gcc_a_exe).unwrap();
        let rep_only_b = probe_with_paths(vec![gcc_b_bin.clone()]).await;
        assert_eq!(rep_only_b.compiler_profiles.len(), 1);
        assert_eq!(
            rep_only_b.compiler_profiles[0].profile_id,
            prof_b.profile_id
        );

        let sel_missing_a = resolve_target_toolchain_profile(
            Some("app.elf"),
            None,
            &BTreeMap::new(),
            None,
            CompilerFamily::ArmGnu,
            Some(&local_cfg),
            &BTreeMap::new(),
            &rep_only_b.compiler_profiles,
            None,
        );
        assert!(
            sel_missing_a.resolved_profile.is_none(),
            "removed bound installation A must not silently resolve to installation B"
        );
        assert_eq!(
            sel_missing_a.selection_source,
            ProfileSelectionSource::NoneAvailable
        );
        assert!(!sel_missing_a.satisfies_requirement);
        assert!(
            sel_missing_a
                .warning
                .as_deref()
                .is_some_and(|w| w.contains(&prof_a.profile_id)),
            "expected explicit missing warning naming {}, got {:?}",
            prof_a.profile_id,
            sel_missing_a.warning
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
