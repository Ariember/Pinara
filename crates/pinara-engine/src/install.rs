use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use pinara_core::{
    DEFAULT_INSTALL_TIMEOUT_SECS, InstallJobId, InstallOutcome, InstallRecipe, InstallTarget,
    MAX_INSTALL_RECENT_LINES, OutputLimits, PackageManagerKind, ProcessExitStatus,
    ProcessOutputChunk, ProcessRequest, TaskId, classify_install_exit_code,
    clean_install_output_lines, strip_windows_verbatim_prefix,
};
use tokio::sync::mpsc;

use crate::process::{CancelToken, ProcessRunner};

const MAX_INSTALL_STDOUT_BYTES: usize = 1024 * 1024;
const MAX_INSTALL_STDERR_BYTES: usize = 512 * 1024;

static INSTALL_TASK_COUNTER: AtomicU64 = AtomicU64::new(500_000);

/// Concrete resolved command for a local package manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPackageManager {
    pub manager: PackageManagerKind,
    pub executable: PathBuf,
    /// Optional prefix arguments (e.g. `["-m", "pip"]` when falling back to `python.exe`).
    pub prefix_args: Vec<String>,
}

impl ResolvedPackageManager {
    pub fn build_args(&self, recipe: &InstallRecipe) -> Vec<String> {
        let mut args = Vec::with_capacity(self.prefix_args.len() + recipe.args.len());
        args.extend(self.prefix_args.iter().cloned());
        args.extend(recipe.args.iter().map(|s| (*s).to_string()));
        args
    }
}

/// Snapshot of locally available package managers discovered on the host machine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageManagerInventory {
    pub managers: BTreeMap<PackageManagerKind, ResolvedPackageManager>,
}

impl PackageManagerInventory {
    pub fn available_kinds(&self) -> BTreeSet<PackageManagerKind> {
        self.managers.keys().copied().collect()
    }

    pub fn get(&self, kind: PackageManagerKind) -> Option<&ResolvedPackageManager> {
        self.managers.get(&kind)
    }
}

/// Cleaned progress line emitted while a quick-install job is running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallProgressUpdate {
    pub job_id: InstallJobId,
    pub target: InstallTarget,
    pub line: String,
}

/// Execution options for [`run_quick_install`].
#[derive(Debug, Clone)]
pub struct QuickInstallOptions {
    pub working_dir: PathBuf,
    pub timeout: Duration,
}

impl QuickInstallOptions {
    pub fn for_working_dir(working_dir: PathBuf) -> Self {
        Self {
            working_dir,
            timeout: Duration::from_secs(DEFAULT_INSTALL_TIMEOUT_SECS),
        }
    }
}

/// Probes available package managers on a blocking thread so the UI thread never performs I/O.
pub async fn detect_package_managers() -> PackageManagerInventory {
    tokio::task::spawn_blocking(|| detect_package_managers_in_env(None, true))
        .await
        .unwrap_or_default()
}

/// Synchronous package manager discovery (also used by deterministic unit tests with custom `PATH`).
pub fn detect_package_managers_in_env(
    path_env: Option<&OsStr>,
    include_common_dirs: bool,
) -> PackageManagerInventory {
    let search_dirs = collect_package_manager_search_dirs(path_env, include_common_dirs);
    let mut managers = BTreeMap::new();

    if let Some(exe) = find_executable_in_dirs(&search_dirs, &["winget"]) {
        managers.insert(
            PackageManagerKind::Winget,
            ResolvedPackageManager {
                manager: PackageManagerKind::Winget,
                executable: exe,
                prefix_args: Vec::new(),
            },
        );
    }

    if let Some(exe) = find_executable_in_dirs(&search_dirs, &["uv"]) {
        managers.insert(
            PackageManagerKind::Uv,
            ResolvedPackageManager {
                manager: PackageManagerKind::Uv,
                executable: exe,
                prefix_args: Vec::new(),
            },
        );
    }

    if let Some(exe) = find_executable_in_dirs(&search_dirs, &["pip", "pip3"]) {
        managers.insert(
            PackageManagerKind::Pip,
            ResolvedPackageManager {
                manager: PackageManagerKind::Pip,
                executable: exe,
                prefix_args: Vec::new(),
            },
        );
    } else if let Some(py_exe) = find_executable_in_dirs(&search_dirs, &["python", "python3", "py"])
    {
        managers.insert(
            PackageManagerKind::Pip,
            ResolvedPackageManager {
                manager: PackageManagerKind::Pip,
                executable: py_exe,
                prefix_args: vec!["-m".to_string(), "pip".to_string()],
            },
        );
    }

    if let Some(exe) = find_executable_in_dirs(&search_dirs, &["npm"]) {
        managers.insert(
            PackageManagerKind::Npm,
            ResolvedPackageManager {
                manager: PackageManagerKind::Npm,
                executable: exe,
                prefix_args: Vec::new(),
            },
        );
    }

    if let Some(exe) = find_executable_in_dirs(&search_dirs, &["rustup"]) {
        managers.insert(
            PackageManagerKind::Rustup,
            ResolvedPackageManager {
                manager: PackageManagerKind::Rustup,
                executable: exe,
                prefix_args: Vec::new(),
            },
        );
    }

    if let Some(exe) = find_executable_in_dirs(&search_dirs, &["scoop"]) {
        managers.insert(
            PackageManagerKind::Scoop,
            ResolvedPackageManager {
                manager: PackageManagerKind::Scoop,
                executable: exe,
                prefix_args: Vec::new(),
            },
        );
    }

    if let Some(exe) = find_executable_in_dirs(&search_dirs, &["choco"]) {
        managers.insert(
            PackageManagerKind::Choco,
            ResolvedPackageManager {
                manager: PackageManagerKind::Choco,
                executable: exe,
                prefix_args: Vec::new(),
            },
        );
    }

    PackageManagerInventory { managers }
}

/// Runs a single quick-install recipe via [`ProcessRunner`] with live progress streaming,
/// cancellation, timeout, bounded output, and Windows Job Object process-tree cleanup.
pub async fn run_quick_install(
    job_id: InstallJobId,
    target: InstallTarget,
    recipe: InstallRecipe,
    resolved_manager: ResolvedPackageManager,
    options: QuickInstallOptions,
    cancel: CancelToken,
    progress_tx: Option<mpsc::Sender<InstallProgressUpdate>>,
) -> InstallOutcome {
    if cancel.is_cancelled() {
        return InstallOutcome::Cancelled;
    }

    let safe_working_dir = if options.working_dir.is_dir() {
        options.working_dir
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    };

    let task_id = TaskId(INSTALL_TASK_COUNTER.fetch_add(1, Ordering::Relaxed));
    let args = resolved_manager.build_args(&recipe);
    let mut request = ProcessRequest::new(
        task_id,
        resolved_manager.executable.as_os_str(),
        safe_working_dir,
    )
    .args(args)
    .timeout(Some(options.timeout))
    .output_limits(OutputLimits {
        max_stdout_bytes: MAX_INSTALL_STDOUT_BYTES,
        max_stderr_bytes: MAX_INSTALL_STDERR_BYTES,
    });

    let proxy = crate::network::proxy();
    proxy.configure_process(&mut request);
    if resolved_manager.manager == PackageManagerKind::Winget {
        match proxy {
            crate::network::Proxy::System => {}
            crate::network::Proxy::Direct => request.args.push("--no-proxy".into()),
            crate::network::Proxy::Custom(url) => {
                request.args.extend(["--proxy".into(), url.into()])
            }
        }
    }

    // Reduce unnecessary interactive prompts or ANSI formatting when supported.
    request.environment_overrides.insert(
        OsString::from("PIP_DISABLE_PIP_VERSION_CHECK"),
        OsString::from("1"),
    );
    request
        .environment_overrides
        .insert(OsString::from("NO_COLOR"), OsString::from("1"));

    let (chunk_tx, mut chunk_rx) = mpsc::channel::<ProcessOutputChunk>(64);
    let forward_task = tokio::spawn(async move {
        let mut recent: Vec<String> = Vec::new();
        while let Some(chunk) = chunk_rx.recv().await {
            for line in clean_install_output_lines(&chunk.text_lossy) {
                if recent.last().is_some_and(|prev| prev == &line) {
                    continue;
                }
                if recent.len() >= MAX_INSTALL_RECENT_LINES {
                    recent.remove(0);
                }
                recent.push(line.clone());
                if let Some(tx) = &progress_tx {
                    let _ = tx.try_send(InstallProgressUpdate {
                        job_id,
                        target,
                        line,
                    });
                }
            }
        }
        recent
    });

    let runner = ProcessRunner::new();
    let result = runner.run(request, cancel, Some(chunk_tx)).await;
    let recent_lines = forward_task.await.unwrap_or_default();

    match result.status {
        ProcessExitStatus::Exited(code) => {
            if let Some(already_installed) = classify_install_exit_code(recipe.manager, code) {
                let summary = if already_installed {
                    pinara_core::tr!(
                        "engine.tools.install_already_installed",
                        target = target.display_name()
                    )
                } else {
                    let secs = format!("{:.1}", result.duration_ms as f64 / 1000.0);
                    pinara_core::tr!(
                        "engine.tools.install_succeeded",
                        manager = recipe.manager.display_name(),
                        target = target.display_name(),
                        secs = secs
                    )
                };
                InstallOutcome::Succeeded {
                    already_installed,
                    duration_ms: result.duration_ms,
                    summary,
                }
            } else {
                let detail = extract_failure_detail(
                    &recent_lines,
                    &result.stderr_lossy(),
                    &result.stdout_lossy(),
                );
                let summary = pinara_core::tr!(
                    "engine.tools.install_failed",
                    manager = recipe.manager.display_name(),
                    code = code
                );
                InstallOutcome::Failed {
                    exit_code: Some(code),
                    summary,
                    detail,
                }
            }
        }
        ProcessExitStatus::TimedOut => InstallOutcome::TimedOut {
            timeout_secs: options.timeout.as_secs(),
        },
        ProcessExitStatus::Cancelled => InstallOutcome::Cancelled,
        ProcessExitStatus::SpawnFailed(msg) => InstallOutcome::Failed {
            exit_code: None,
            summary: pinara_core::tr!(
                "engine.tools.install_spawn_failed",
                manager = recipe.manager.display_name()
            ),
            detail: msg,
        },
        ProcessExitStatus::Terminated => InstallOutcome::Failed {
            exit_code: None,
            summary: pinara_core::tr!("engine.tools.install_terminated").to_string(),
            detail: extract_failure_detail(
                &recent_lines,
                &result.stderr_lossy(),
                &result.stdout_lossy(),
            ),
        },
    }
}

fn extract_failure_detail(recent_lines: &[String], stderr: &str, stdout: &str) -> String {
    let stderr_lines = clean_install_output_lines(stderr);
    if !stderr_lines.is_empty() {
        return take_tail_lines(&stderr_lines, 4);
    }
    if !recent_lines.is_empty() {
        return take_tail_lines(recent_lines, 4);
    }
    let stdout_lines = clean_install_output_lines(stdout);
    if !stdout_lines.is_empty() {
        return take_tail_lines(&stdout_lines, 4);
    }
    pinara_core::tr!("engine.tools.install_no_error_detail").to_string()
}

fn take_tail_lines(lines: &[String], count: usize) -> String {
    let start = lines.len().saturating_sub(count);
    lines[start..].join(" | ")
}

fn collect_package_manager_search_dirs(
    path_env: Option<&OsStr>,
    include_common_dirs: bool,
) -> Vec<PathBuf> {
    let mut dirs_out = Vec::new();
    let owned_path = path_env
        .map(OsString::from)
        .or_else(|| std::env::var_os("PATH"));
    if let Some(raw) = owned_path.as_deref() {
        dirs_out.extend(std::env::split_paths(raw));
    }

    if !include_common_dirs {
        return dirs_out;
    }

    if let Some(home) = dirs::home_dir() {
        dirs_out.push(home.join(".cargo").join("bin"));
        dirs_out.push(home.join(".local").join("bin"));
        dirs_out.push(home.join("scoop").join("shims"));
    }

    #[cfg(windows)]
    {
        if let Some(lad) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            dirs_out.push(lad.join("Microsoft").join("WindowsApps"));
            dirs_out.push(lad.join("Microsoft").join("WinGet").join("Links"));
        }
        if let Some(pf) = std::env::var_os("ProgramFiles").map(PathBuf::from) {
            dirs_out.push(pf.join("nodejs"));
        }
        dirs_out.push(PathBuf::from(r"C:\ProgramData\chocolatey\bin"));
    }

    dirs_out
}

fn find_executable_in_dirs(search_dirs: &[PathBuf], stems: &[&str]) -> Option<PathBuf> {
    for dir in search_dirs {
        if !dir.is_dir() {
            continue;
        }
        for &stem in stems {
            #[cfg(windows)]
            let candidates = [
                format!("{stem}.exe"),
                format!("{stem}.cmd"),
                format!("{stem}.bat"),
            ];
            #[cfg(not(windows))]
            let candidates = [stem.to_string()];

            for name in &candidates {
                let path = dir.join(name);
                if is_usable_file(&path) {
                    return Some(strip_windows_verbatim_prefix(&path));
                }
            }
        }
    }
    None
}

fn is_usable_file(path: &Path) -> bool {
    path.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinara_core::{FormatterTool, ToolKind, recipes_for_target};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pinara-install-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[cfg(windows)]
    fn write_cmd_shim(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, body).expect("write cmd shim");
        path
    }

    #[cfg(windows)]
    #[test]
    fn detects_package_managers_and_python_m_pip_fallback() {
        let dir = unique_temp_dir("detect");
        write_cmd_shim(&dir, "winget.cmd", "@echo off\r\necho winget\r\n");
        write_cmd_shim(&dir, "python.cmd", "@echo off\r\necho python\r\n");
        write_cmd_shim(&dir, "npm.cmd", "@echo off\r\necho npm\r\n");

        let path_env = std::env::join_paths([&dir]).unwrap();
        let inv = detect_package_managers_in_env(Some(path_env.as_os_str()), false);

        assert!(inv.get(PackageManagerKind::Winget).is_some());
        assert!(inv.get(PackageManagerKind::Npm).is_some());
        assert!(inv.get(PackageManagerKind::Uv).is_none());

        let pip = inv
            .get(PackageManagerKind::Pip)
            .expect("should fall back to python -m pip");
        assert_eq!(pip.prefix_args, vec!["-m", "pip"]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn runs_quick_install_streams_progress_and_handles_winget_already_installed() {
        let dir = unique_temp_dir("success");
        let shim = write_cmd_shim(
            &dir,
            "winget.cmd",
            "@echo off\r\necho -\r\necho Found LLVM [LLVM.LLVM]\r\necho Downloading package...\r\nexit /b 0\r\n",
        );

        let recipe = recipes_for_target(InstallTarget::Tool(ToolKind::Clangd))[0];
        let manager = ResolvedPackageManager {
            manager: PackageManagerKind::Winget,
            executable: shim,
            prefix_args: Vec::new(),
        };

        let (tx, mut rx) = mpsc::channel(16);
        let outcome = run_quick_install(
            InstallJobId(1),
            InstallTarget::Tool(ToolKind::Clangd),
            recipe,
            manager,
            QuickInstallOptions {
                working_dir: dir.clone(),
                timeout: Duration::from_secs(10),
            },
            CancelToken::new(),
            Some(tx),
        )
        .await;

        assert!(
            matches!(
                outcome,
                InstallOutcome::Succeeded {
                    already_installed: false,
                    ..
                }
            ),
            "expected Succeeded, got {outcome:?}"
        );

        let mut received = Vec::new();
        while let Ok(upd) = rx.try_recv() {
            received.push(upd.line);
        }
        assert!(received.iter().any(|l| l.contains("Found LLVM")));
        assert!(received.iter().any(|l| l.contains("Downloading")));

        // Verify WinGet ALREADY_INSTALLED exit code (-1978335189) is treated as success
        let already_shim = write_cmd_shim(
            &dir,
            "winget-already.cmd",
            "@echo off\r\necho No applicable update found.\r\nexit /b -1978335189\r\n",
        );
        let outcome2 = run_quick_install(
            InstallJobId(2),
            InstallTarget::Tool(ToolKind::Clangd),
            recipe,
            ResolvedPackageManager {
                manager: PackageManagerKind::Winget,
                executable: already_shim,
                prefix_args: Vec::new(),
            },
            QuickInstallOptions {
                working_dir: dir.clone(),
                timeout: Duration::from_secs(10),
            },
            CancelToken::new(),
            None,
        )
        .await;
        assert!(
            matches!(
                outcome2,
                InstallOutcome::Succeeded {
                    already_installed: true,
                    ..
                }
            ),
            "expected already_installed success, got {outcome2:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn cancels_long_running_install_cleanly() {
        let dir = unique_temp_dir("cancel");
        let slow_shim = write_cmd_shim(
            &dir,
            "slow-pip.cmd",
            "@echo off\r\necho Installing cmakelang...\r\nping -n 30 127.0.0.1 >nul\r\n",
        );
        let recipe = recipes_for_target(InstallTarget::Formatter(FormatterTool::CmakeFormat))[1];
        let manager = ResolvedPackageManager {
            manager: PackageManagerKind::Pip,
            executable: slow_shim,
            prefix_args: Vec::new(),
        };

        let cancel = CancelToken::new();
        let cancel_clone = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(250)).await;
            cancel_clone.cancel();
        });

        let outcome = run_quick_install(
            InstallJobId(3),
            InstallTarget::Formatter(FormatterTool::CmakeFormat),
            recipe,
            manager,
            QuickInstallOptions {
                working_dir: dir.clone(),
                timeout: Duration::from_secs(15),
            },
            cancel,
            None,
        )
        .await;

        assert_eq!(outcome, InstallOutcome::Cancelled);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
