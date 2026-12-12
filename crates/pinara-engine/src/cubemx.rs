use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use pinara_core::{
    DEFAULT_IGNORED_DIRS, FilePathKey, PinaraError, ToolPathSource,
    ioc_project_roots_from_relative_iocs, is_ioc_path, strip_windows_verbatim_prefix,
};

use crate::process::CancelToken;

/// Options controlling read-only discovery of a local `STM32CubeMX` installation.
///
/// Discovery strictly checks filesystem paths and NEVER executes `STM32CubeMX.exe` (which is a
/// desktop Java GUI launcher that would pop up a window if invoked with `--version`).
#[derive(Debug, Clone)]
pub struct CubeMxDiscoveryOptions {
    pub search_path_env: Option<OsString>,
    pub extra_search_dirs: Vec<PathBuf>,
    pub include_system_common_dirs: bool,
    pub include_cmd_shims: bool,
}

impl Default for CubeMxDiscoveryOptions {
    fn default() -> Self {
        Self {
            search_path_env: std::env::var_os("PATH"),
            extra_search_dirs: Vec::new(),
            include_system_common_dirs: true,
            include_cmd_shims: false,
        }
    }
}

/// Snapshot of local `STM32CubeMX` executable resolution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CubeMxProbeResult {
    pub configured_path: Option<PathBuf>,
    pub resolved_path: Option<PathBuf>,
    pub source: Option<ToolPathSource>,
    pub candidate_paths: Vec<PathBuf>,
    pub error: Option<String>,
}

impl CubeMxProbeResult {
    pub fn is_ready(&self) -> bool {
        self.resolved_path.is_some()
    }
}

/// Read-only asynchronous discovery of `STM32CubeMX.exe` on the local machine.
///
/// - Honors an explicit user override (`configured_path`) first; if configured and invalid/missing,
///   reports a clear `error` instead of silently substituting an unexpected binary.
/// - Scans `extra_search_dirs`, `PATH`, and common STMicroelectronics installation directories.
pub async fn discover_cubemx(
    configured_path: Option<PathBuf>,
    options: CubeMxDiscoveryOptions,
    cancel: CancelToken,
) -> CubeMxProbeResult {
    tokio::task::spawn_blocking(move || discover_cubemx_sync(configured_path, &options, &cancel))
        .await
        .unwrap_or_default()
}

fn discover_cubemx_sync(
    configured_path: Option<PathBuf>,
    options: &CubeMxDiscoveryOptions,
    cancel: &CancelToken,
) -> CubeMxProbeResult {
    let normalized_configured = configured_path.and_then(|p| {
        let trimmed = p.to_string_lossy().trim().to_string();
        (!trimmed.is_empty()).then(|| strip_windows_verbatim_prefix(Path::new(&trimmed)))
    });

    let mut result = CubeMxProbeResult {
        configured_path: normalized_configured.clone(),
        ..Default::default()
    };

    if cancel.is_cancelled() {
        return result;
    }

    let mut seen = HashSet::new();
    let mut candidates: Vec<(PathBuf, ToolPathSource)> = Vec::new();
    let exe_names = cubemx_executable_names(options.include_cmd_shims);

    if let Some(cfg_path) = &normalized_configured {
        if !cfg_path.exists() {
            result.error = Some(pinara_core::tr!(
                "engine.cubemx.exe_not_found",
                path = cfg_path.display()
            ));
        } else if !cfg_path.is_file() {
            result.error = Some(pinara_core::tr!(
                "engine.cubemx.exe_not_a_file",
                path = cfg_path.display()
            ));
        } else {
            let clean = strip_windows_verbatim_prefix(cfg_path);
            seen.insert(FilePathKey::from_path(&clean));
            result.resolved_path = Some(clean.clone());
            result.source = Some(ToolPathSource::ConfiguredManual);
            candidates.push((clean, ToolPathSource::ConfiguredManual));
        }
    }

    // 1. User extra search directories
    for dir in &options.extra_search_dirs {
        if cancel.is_cancelled() {
            break;
        }
        collect_cubemx_in_dir(
            dir,
            &exe_names,
            ToolPathSource::ExtraSearchDir,
            &mut seen,
            &mut candidates,
        );
        collect_cubemx_in_dir(
            &dir.join("STM32CubeMX"),
            &exe_names,
            ToolPathSource::ExtraSearchDir,
            &mut seen,
            &mut candidates,
        );
    }

    // 2. PATH environment directories
    if let Some(path_os) = &options.search_path_env {
        for dir in std::env::split_paths(path_os) {
            if cancel.is_cancelled() {
                break;
            }
            collect_cubemx_in_dir(
                &dir,
                &exe_names,
                ToolPathSource::PathEnv,
                &mut seen,
                &mut candidates,
            );
        }
    }

    // 3. Common STMicroelectronics installation locations on Windows
    if options.include_system_common_dirs && !cancel.is_cancelled() {
        for dir in common_cubemx_install_dirs() {
            if cancel.is_cancelled() {
                break;
            }
            collect_cubemx_in_dir(
                &dir,
                &exe_names,
                ToolPathSource::CommonInstallDir,
                &mut seen,
                &mut candidates,
            );
        }
    }

    if normalized_configured.is_none()
        && let Some((first_path, first_src)) = candidates.first()
    {
        result.resolved_path = Some(first_path.clone());
        result.source = Some(*first_src);
    }

    result.candidate_paths = candidates.into_iter().map(|(p, _)| p).collect();
    result
}

fn cubemx_executable_names(include_cmd_shims: bool) -> Vec<&'static str> {
    #[cfg(windows)]
    let mut names = vec!["STM32CubeMX.exe"];
    #[cfg(not(windows))]
    let mut names = vec!["STM32CubeMX"];

    if include_cmd_shims {
        names.push("STM32CubeMX.cmd");
        names.push("STM32CubeMX.bat");
    }
    names
}

fn collect_cubemx_in_dir(
    dir: &Path,
    exe_names: &[&str],
    source: ToolPathSource,
    seen: &mut HashSet<FilePathKey>,
    out: &mut Vec<(PathBuf, ToolPathSource)>,
) {
    if !dir.is_dir() {
        return;
    }
    for name in exe_names {
        let candidate = dir.join(name);
        if candidate.is_file() {
            let clean = strip_windows_verbatim_prefix(&candidate);
            if seen.insert(FilePathKey::from_path(&clean)) {
                out.push((clean, source));
            }
        }
    }
}

fn common_cubemx_install_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for env_key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(pf) = std::env::var_os(env_key).map(PathBuf::from) {
            dirs.push(
                pf.join("STMicroelectronics")
                    .join("STM32Cube")
                    .join("STM32CubeMX"),
            );
            dirs.push(pf.join("STMicroelectronics").join("STM32CubeMX"));
        }
    }
    if let Some(lad) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        dirs.push(
            lad.join("Programs")
                .join("STMicroelectronics")
                .join("STM32Cube")
                .join("STM32CubeMX"),
        );
    }
    for drive in [r"C:\", r"D:\", r"E:\"] {
        let root = PathBuf::from(drive);
        dirs.push(
            root.join("Program Files")
                .join("STMicroelectronics")
                .join("STM32Cube")
                .join("STM32CubeMX"),
        );
        dirs.push(root.join("ST").join("STM32CubeMX"));
        dirs.push(
            root.join("STMicroelectronics")
                .join("STM32Cube")
                .join("STM32CubeMX"),
        );
    }
    dirs
}

/// Synchronously scans `workspace_root` (root level and 1st-level non-ignored folders)
/// for STM32CubeMX `*.ioc` project files, returning relative paths sorted root-first.
pub fn scan_workspace_ioc_files_sync(workspace_root: &Path, cancel: &CancelToken) -> Vec<PathBuf> {
    let clean_root = strip_windows_verbatim_prefix(workspace_root);
    let mut root_iocs = Vec::new();
    let mut sub_dirs = Vec::new();

    let Ok(rd) = std::fs::read_dir(&clean_root) else {
        return Vec::new();
    };

    for entry in rd.flatten() {
        if cancel.is_cancelled() {
            return Vec::new();
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_file() && is_ioc_path(Path::new(&name)) {
            root_iocs.push(PathBuf::from(name));
        } else if ft.is_dir() && !is_ignored_scan_dir(&name) {
            sub_dirs.push((name, entry.path()));
        }
    }

    root_iocs.sort_by_key(|p| p.to_string_lossy().to_ascii_lowercase());

    let mut nested_iocs = Vec::new();
    for (dir_name, dir_path) in sub_dirs {
        if cancel.is_cancelled() {
            break;
        }
        let Ok(sub_rd) = std::fs::read_dir(&dir_path) else {
            continue;
        };
        for sub_entry in sub_rd.flatten() {
            let sub_name = sub_entry.file_name().to_string_lossy().into_owned();
            if is_ioc_path(Path::new(&sub_name))
                && sub_entry.file_type().is_ok_and(|ft| ft.is_file())
            {
                nested_iocs.push(PathBuf::from(&dir_name).join(sub_name));
            }
        }
    }
    nested_iocs.sort_by_key(|p| p.to_string_lossy().to_ascii_lowercase());

    root_iocs.extend(nested_iocs);
    root_iocs
}

/// Discovers deduplicated absolute CubeMX `.ioc` project roots (workspace root and/or 1st-level
/// project subdirectories) so the filesystem watcher and workbench UI share one classification basis.
pub fn discover_cubemx_project_roots_sync(workspace_root: &Path) -> Vec<PathBuf> {
    let cancel = CancelToken::new();
    let relative_iocs = scan_workspace_ioc_files_sync(workspace_root, &cancel);
    ioc_project_roots_from_relative_iocs(workspace_root, &relative_iocs)
}

/// Asynchronously scans `workspace_root` (root level and 1st-level non-ignored folders)
/// for STM32CubeMX `*.ioc` project files, returning relative paths sorted root-first.
pub async fn scan_workspace_ioc_files(
    workspace_root: PathBuf,
    cancel: CancelToken,
) -> Vec<PathBuf> {
    tokio::task::spawn_blocking(move || scan_workspace_ioc_files_sync(&workspace_root, &cancel))
        .await
        .unwrap_or_default()
}

fn is_ignored_scan_dir(name: &str) -> bool {
    if name.starts_with('.')
        || name.eq_ignore_ascii_case("Objects")
        || name.eq_ignore_ascii_case("Listings")
    {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    if lower == "build"
        || lower.starts_with("build-")
        || lower.starts_with("build_")
        || lower.starts_with("cmake-build-")
    {
        return true;
    }
    DEFAULT_IGNORED_DIRS
        .iter()
        .any(|ignored| name.eq_ignore_ascii_case(ignored))
}

/// Validates and launches `STM32CubeMX` as an independent desktop GUI process opening `ioc_path`.
///
/// Runs entirely off the UI thread and detaches the spawned GUI process so closing Pinara or
/// exceeding CLI tool timeouts never kills the user's open STM32CubeMX window.
pub async fn launch_cubemx_ioc(
    cubemx_executable: PathBuf,
    ioc_path: PathBuf,
    working_dir: PathBuf,
) -> Result<u32, PinaraError> {
    let clean_exe = strip_windows_verbatim_prefix(&cubemx_executable);
    let exe_meta = tokio::fs::metadata(&clean_exe).await.map_err(|_| {
        PinaraError::InvalidState(pinara_core::tr!(
            "engine.cubemx.exe_not_found",
            path = clean_exe.display()
        ))
    })?;
    if !exe_meta.is_file() {
        return Err(PinaraError::InvalidState(pinara_core::tr!(
            "engine.cubemx.exe_not_a_file",
            path = clean_exe.display()
        )));
    }

    let clean_ioc = strip_windows_verbatim_prefix(&ioc_path);
    if !is_ioc_path(&clean_ioc) {
        return Err(PinaraError::InvalidState(pinara_core::tr!(
            "engine.cubemx.ioc_invalid_ext",
            path = clean_ioc.display()
        )));
    }
    let ioc_meta = tokio::fs::metadata(&clean_ioc).await.map_err(|_| {
        PinaraError::InvalidState(pinara_core::tr!(
            "engine.cubemx.ioc_not_found",
            path = clean_ioc.display()
        ))
    })?;
    if !ioc_meta.is_file() {
        return Err(PinaraError::InvalidState(pinara_core::tr!(
            "engine.cubemx.ioc_not_found",
            path = clean_ioc.display()
        )));
    }

    let clean_cwd = strip_windows_verbatim_prefix(&working_dir);
    let effective_cwd = if tokio::fs::metadata(&clean_cwd)
        .await
        .is_ok_and(|m| m.is_dir())
    {
        clean_cwd
    } else {
        clean_ioc
            .parent()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
    };

    let mut cmd = tokio::process::Command::new(&clean_exe);
    cmd.arg(&clean_ioc)
        .current_dir(&effective_cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let child = cmd.spawn().map_err(|err| {
        PinaraError::InvalidState(pinara_core::tr!("engine.cubemx.launch_failed", err = err))
    })?;
    Ok(child.id().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    fn unique_cubemx_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pinara-cubemx-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp cubemx dir");
        dir
    }

    #[tokio::test]
    async fn discovers_cubemx_honors_manual_override_and_scans_ioc_files() {
        let root = unique_cubemx_dir("discover");
        let install_dir = root.join("STM32CubeMX");
        std::fs::create_dir_all(&install_dir).unwrap();
        let shim = install_dir.join("STM32CubeMX.cmd");
        std::fs::write(&shim, "@echo off\r\n").unwrap();

        let opts = CubeMxDiscoveryOptions {
            search_path_env: None,
            extra_search_dirs: vec![root.clone()],
            include_system_common_dirs: false,
            include_cmd_shims: true,
        };

        let found = discover_cubemx(None, opts.clone(), CancelToken::new()).await;
        assert!(found.is_ready());
        assert_eq!(found.resolved_path.as_deref(), Some(shim.as_path()));
        assert_eq!(found.source, Some(ToolPathSource::ExtraSearchDir));

        // Explicit invalid manual path reports error instead of silently substituting another binary
        let bad = discover_cubemx(
            Some(root.join("missing").join("STM32CubeMX.exe")),
            opts,
            CancelToken::new(),
        )
        .await;
        assert!(!bad.is_ready());
        assert!(bad.error.is_some());
        assert_eq!(bad.candidate_paths, vec![shim.clone()]);

        // Scan .ioc files (root first, ignoring build/ and .pinara/)
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join("build")).unwrap();
        std::fs::create_dir_all(ws.join("SubBoard")).unwrap();
        std::fs::write(ws.join("MainBoard.ioc"), "Mcu.Family=STM32F1\n").unwrap();
        std::fs::write(
            ws.join("SubBoard").join("AuxBoard.ioc"),
            "Mcu.Family=STM32G4\n",
        )
        .unwrap();
        std::fs::write(ws.join("build").join("Ignored.ioc"), "").unwrap();

        let iocs = scan_workspace_ioc_files(ws.clone(), CancelToken::new()).await;
        assert_eq!(
            iocs,
            vec![
                PathBuf::from("MainBoard.ioc"),
                PathBuf::from("SubBoard").join("AuxBoard.ioc"),
            ]
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn launches_cubemx_shim_with_exact_ioc_path_off_thread() {
        let root = unique_cubemx_dir("launch");
        let marker = root.join("launched_arg.txt");
        let shim = root.join("STM32CubeMX.cmd");
        std::fs::write(
            &shim,
            format!("@echo off\r\necho %~1> \"{}\"\r\n", marker.display()),
        )
        .unwrap();
        let ioc = root.join("Demo Board.ioc");
        std::fs::write(&ioc, "Mcu.UserName=STM32F103C8Tx\n").unwrap();

        launch_cubemx_ioc(shim, ioc.clone(), root.clone())
            .await
            .expect("launch cubemx shim");

        let mut observed = None;
        for _ in 0..40 {
            if let Ok(content) = tokio::fs::read_to_string(&marker).await
                && !content.trim().is_empty()
            {
                observed = Some(content.trim().to_string());
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(observed.as_deref(), Some(ioc.to_string_lossy().as_ref()));

        let _ = std::fs::remove_dir_all(&root);
    }
}
