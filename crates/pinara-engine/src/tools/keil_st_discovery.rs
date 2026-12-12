use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use pinara_core::{
    CmsisPackIndex, CompilerFamily, CubeProgrammerInstallation, DiscoveredDirAsset,
    DiscoveredPathAsset, FilePathKey, KeilDiscoveryOrigin, KeilMdkInstallation, KeilMdkStatus,
    OpenOcdInstallation, StEcosystemReport, StLinkGdbServerInstallation, ToolKind, UserToolsConfig,
    parse_tools_ini_bytes, strip_windows_verbatim_prefix,
};

use crate::packs::{PackIndexOptions, discover_cmsis_pack_index_sync};
use crate::process::CancelToken;

/// Snapshot produced by the fast read-only local ecosystem scanner (`T2-02`):
/// Keil MDK (`TOOLS.INI`), ST tools (`CubeMX`, `CubeProgrammer`, `ExternalLoader`, `SVD`),
/// and Level-1 CMSIS-Pack index — zero external process spawning (< 300 ms).
#[derive(Debug, Clone)]
pub struct LocalEcosystemScanResult {
    pub keil_mdk: Option<KeilMdkInstallation>,
    pub st_ecosystem: StEcosystemReport,
    pub cmsis_packs: CmsisPackIndex,
    pub duration_ms: u64,
}

/// Options governing the pure read-only Keil / ST / CMSIS-Pack scan.
#[derive(Debug, Clone)]
pub struct EcosystemScanOptions {
    pub include_system_common_dirs: bool,
    pub include_cmd_shims: bool,
    pub extra_search_dirs: Vec<PathBuf>,
    pub pack_cache_dir: Option<PathBuf>,
    pub untrusted_workspace_root: Option<PathBuf>,
}

impl Default for EcosystemScanOptions {
    fn default() -> Self {
        Self {
            include_system_common_dirs: true,
            include_cmd_shims: false,
            extra_search_dirs: Vec::new(),
            pack_cache_dir: None,
            untrusted_workspace_root: None,
        }
    }
}

/// Asynchronously performs read-only discovery of Keil MDK, ST tools, and Level-1 CMSIS-Packs.
pub async fn discover_local_ecosystem_readonly(
    config: UserToolsConfig,
    options: EcosystemScanOptions,
    cancel: CancelToken,
) -> LocalEcosystemScanResult {
    tokio::task::spawn_blocking(move || {
        discover_local_ecosystem_readonly_sync(&config, &options, &cancel)
    })
    .await
    .unwrap_or_else(|_| LocalEcosystemScanResult {
        keil_mdk: None,
        st_ecosystem: StEcosystemReport::default(),
        cmsis_packs: CmsisPackIndex::empty(),
        duration_ms: 0,
    })
}

/// Synchronously performs strictly read-only filesystem/registry discovery of:
/// 1. Keil MDK (`TOOLS.INI` allowlist without touching license strings, `UV4.exe`, `AC6`, `AC5`);
/// 2. ST official tools (`STM32CubeMX`, `STM32_Programmer_CLI`, `ExternalLoader`, `ST-LINK_gdbserver`, `SVD`);
/// 3. Level-1 CMSIS-Pack `.pdsc` catalog (with lightweight JSON cache when `include_system_common_dirs` or `pack_cache_dir` is set).
pub fn discover_local_ecosystem_readonly_sync(
    config: &UserToolsConfig,
    options: &EcosystemScanOptions,
    cancel: &CancelToken,
) -> LocalEcosystemScanResult {
    let started = Instant::now();
    if cancel.is_cancelled() {
        return LocalEcosystemScanResult {
            keil_mdk: None,
            st_ecosystem: StEcosystemReport::default(),
            cmsis_packs: CmsisPackIndex::empty(),
            duration_ms: 0,
        };
    }

    let mut all_extra = config.extra_search_dirs.clone();
    for dir in &options.extra_search_dirs {
        all_extra.push(dir.clone());
    }

    let keil_mdk = discover_keil_mdk_installation_filtered(
        config.keil_mdk_root.as_deref(),
        &all_extra,
        options.include_system_common_dirs,
        options.include_cmd_shims,
        options.untrusted_workspace_root.as_deref(),
        cancel,
    );

    let st_ecosystem = discover_st_ecosystem_filtered(
        config,
        &all_extra,
        options.include_system_common_dirs,
        options.include_cmd_shims,
        options.untrusted_workspace_root.as_deref(),
        cancel,
    );

    let pack_opts = PackIndexOptions {
        user_pack_roots: config.cmsis_pack_roots.clone(),
        cmsis_pack_root_env: None,
        keil_rte_paths: keil_mdk
            .as_ref()
            .map(|k| k.rte_paths.clone())
            .unwrap_or_default(),
        keil_mdk_root: keil_mdk.as_ref().map(|k| k.root_dir.clone()),
        include_system_roots: options.include_system_common_dirs,
        cache_dir: options.pack_cache_dir.clone(),
    };
    let cmsis_packs = discover_cmsis_pack_index_sync(&pack_opts, cancel);

    LocalEcosystemScanResult {
        keil_mdk,
        st_ecosystem,
        cmsis_packs,
        duration_ms: started.elapsed().as_millis() as u64,
    }
}

/// Resolves the structured OpenOCD `scripts_dir` alongside `exe_path` (or explicit user override).
pub fn resolve_openocd_scripts_dir_sync(
    exe_path: &Path,
    configured_override: Option<&Path>,
) -> Option<PathBuf> {
    match configured_override {
        Some(dir) => super::is_valid_openocd_scripts_dir(dir).then(|| normalize_clean_path(dir)),
        None => super::resolve_openocd_scripts_dir_sync(exe_path),
    }
}

pub fn build_openocd_installation(
    exe_path: &Path,
    version: &str,
    config: &UserToolsConfig,
) -> OpenOcdInstallation {
    let scripts_override = config
        .tools
        .get(&ToolKind::OpenOcd)
        .and_then(|ov| ov.scripts_dir.as_deref())
        .or_else(|| {
            config
                .host_tools
                .get(&pinara_core::HostToolKind::OpenOcd)
                .and_then(|ov| ov.scripts_dir.as_deref())
        });
    let scripts_dir = resolve_openocd_scripts_dir_sync(exe_path, scripts_override);
    let mut target_scripts = Vec::new();
    if let Some(root) = &scripts_dir {
        let mut pending = vec![PathBuf::from("target")];
        while let Some(folder) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(root.join(&folder)) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let relative = folder.join(entry.file_name());
                if kind.is_dir() {
                    pending.push(relative);
                } else if kind.is_file() {
                    let script = relative.to_string_lossy().replace('\\', "/");
                    if pinara_core::flash::is_openocd_target_script(&script) {
                        target_scripts.push(script);
                    }
                }
            }
        }
        target_scripts.sort_unstable();
    }
    OpenOcdInstallation {
        executable: normalize_clean_path(exe_path),
        scripts_dir,
        target_scripts,
        version: version.to_string(),
    }
}

/// Discovers Keil MDK installation in exact §2.1 order:
/// 1. User-configured `keil_mdk_root`
/// 2. Windows Registry `HKLM\SOFTWARE\WOW6432Node\Keil\Products\MDK` (read-only `Path`)
/// 3. Common drives (`C:\Keil_v5`, `D:\Keil_v5`, `E:\Keil_v5`)
/// 4. Extra search directories containing `TOOLS.INI` or `UV4\UV4.exe`.
pub fn discover_keil_mdk_installation(
    explicit_mdk_root: Option<&Path>,
    extra_search_dirs: &[PathBuf],
    include_system_common_dirs: bool,
    include_cmd_shims: bool,
    cancel: &CancelToken,
) -> Option<KeilMdkInstallation> {
    discover_keil_mdk_installation_filtered(
        explicit_mdk_root,
        extra_search_dirs,
        include_system_common_dirs,
        include_cmd_shims,
        None,
        cancel,
    )
}

pub fn discover_keil_mdk_installation_filtered(
    explicit_mdk_root: Option<&Path>,
    extra_search_dirs: &[PathBuf],
    include_system_common_dirs: bool,
    include_cmd_shims: bool,
    untrusted_workspace_root: Option<&Path>,
    cancel: &CancelToken,
) -> Option<KeilMdkInstallation> {
    let mut candidates: Vec<(PathBuf, KeilDiscoveryOrigin)> = Vec::new();
    let mut seen = HashSet::new();

    let mut push_candidate = |dir: PathBuf, origin: KeilDiscoveryOrigin| {
        if dir.as_os_str().is_empty()
            || !dir.is_absolute()
            || untrusted_workspace_root.is_some_and(|u| super::path_is_inside_dir(&dir, u))
        {
            return;
        }
        // Accept `<MDK_ROOT>\UV4\UV4.exe`, `<MDK_ROOT>\UV4`, or `<MDK_ROOT>\TOOLS.INI`
        let normalized_root = normalize_possible_mdk_root(&dir);
        if !normalized_root.is_absolute()
            || !normalized_root.is_dir()
            || untrusted_workspace_root
                .is_some_and(|u| super::path_is_inside_dir(&normalized_root, u))
        {
            return;
        }
        let clean = normalize_clean_path(&normalized_root);
        if seen.insert(FilePathKey::from_path(&clean)) {
            candidates.push((clean, origin));
        }
    };

    if let Some(user_root) = explicit_mdk_root {
        push_candidate(user_root.to_path_buf(), KeilDiscoveryOrigin::UserConfigured);
    }

    if include_system_common_dirs && !cancel.is_cancelled() {
        for reg_root in query_keil_mdk_registry_roots() {
            push_candidate(reg_root, KeilDiscoveryOrigin::WindowsRegistry);
        }
        for drive_root in [
            PathBuf::from(r"C:\Keil_v5"),
            PathBuf::from(r"D:\Keil_v5"),
            PathBuf::from(r"E:\Keil_v5"),
        ] {
            push_candidate(drive_root, KeilDiscoveryOrigin::CommonInstallDir);
        }
    }

    for extra in extra_search_dirs {
        if cancel.is_cancelled() {
            break;
        }
        push_candidate(extra.clone(), KeilDiscoveryOrigin::ExtraSearchDir);
    }

    for (root_dir, origin) in candidates {
        if cancel.is_cancelled() {
            return None;
        }
        if let Some(inst) = inspect_keil_mdk_root(&root_dir, origin, include_cmd_shims) {
            return Some(inst);
        }
    }

    None
}

fn normalize_possible_mdk_root(input: &Path) -> PathBuf {
    if input.is_file() {
        let fname = input
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if fname == "tools.ini"
            && let Some(parent) = input.parent()
        {
            return parent.to_path_buf();
        }
        if (fname == "uv4.exe" || fname == "uv4.cmd")
            && let Some(uv4_dir) = input.parent()
            && let Some(root) = uv4_dir.parent()
        {
            return root.to_path_buf();
        }
    }
    if input
        .file_name()
        .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("uv4"))
        && let Some(parent) = input.parent()
    {
        return parent.to_path_buf();
    }
    input.to_path_buf()
}

fn inspect_keil_mdk_root(
    root_dir: &Path,
    origin: KeilDiscoveryOrigin,
    include_cmd_shims: bool,
) -> Option<KeilMdkInstallation> {
    let tools_ini_path = find_case_insensitive_child(root_dir, "TOOLS.INI").filter(|p| p.is_file());
    let uv4_dir = root_dir.join("UV4");
    let uv4_executable = find_executable_in_dir(&uv4_dir, "UV4", include_cmd_shims);

    if tools_ini_path.is_none() && uv4_executable.is_none() && !root_dir.join("ARM").is_dir() {
        return None;
    }

    let ini_summary = tools_ini_path
        .as_deref()
        .and_then(|p| std::fs::read(p).ok())
        .map(|bytes| parse_tools_ini_bytes(&bytes, root_dir))
        .unwrap_or_default();

    let arm_base = ini_summary
        .arm_dir
        .clone()
        .filter(|d| d.is_dir())
        .unwrap_or_else(|| root_dir.join("ARM"));

    let mut ac6_roots = Vec::new();
    let mut ac5_roots = Vec::new();
    let mut seen_compilers = HashSet::new();

    let mut check_compiler_dir = |dir: PathBuf| {
        if !dir.is_dir() {
            return;
        }
        let clean = normalize_clean_path(&dir);
        let key = FilePathKey::from_path(&clean);
        if !seen_compilers.insert(key) {
            return;
        }
        let bin = clean.join("bin");
        if find_executable_in_dir(&bin, "armclang", include_cmd_shims).is_some() {
            ac6_roots.push(clean);
        } else if find_executable_in_dir(&bin, "armcc", include_cmd_shims).is_some() {
            ac5_roots.push(clean);
        }
    };

    // 1. Registered compiler subdirs from `TOOLS.INI`
    for reg_dir in &ini_summary.registered_compiler_dirs {
        check_compiler_dir(reg_dir.clone());
    }

    // 2. Standard `<ARM_DIR>\ARMCLANG*` and `<ARM_DIR>\ARMCC*` / `ARM_Compiler_*` subdirs
    check_compiler_dir(arm_base.join("ARMCLANG"));
    check_compiler_dir(arm_base.join("ARMCC"));
    if let Ok(entries) = std::fs::read_dir(&arm_base) {
        for entry in entries.flatten().take(48) {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.starts_with("armclang")
                || name.starts_with("armcc")
                || name.starts_with("arm_compiler")
            {
                check_compiler_dir(entry.path());
            }
        }
    }

    if tools_ini_path.is_none()
        && uv4_executable.is_none()
        && ac6_roots.is_empty()
        && ac5_roots.is_empty()
    {
        return None;
    }

    let status = match (!ac6_roots.is_empty(), !ac5_roots.is_empty()) {
        (true, true) => KeilMdkStatus::ReadyBoth,
        (true, false) => KeilMdkStatus::Ac6ReadyAc5Missing,
        (false, true) => KeilMdkStatus::Ac5ReadyAc6Missing,
        (false, false) => KeilMdkStatus::Uv4OnlyNoCompiler,
    };

    Some(KeilMdkInstallation {
        root_dir: normalize_clean_path(root_dir),
        origin,
        tools_ini_path: tools_ini_path.map(|p| normalize_clean_path(&p)),
        uv4_executable: uv4_executable.map(|p| normalize_clean_path(&p)),
        mdk_version: ini_summary.mdk_version,
        rte_paths: ini_summary
            .rte_paths
            .into_iter()
            .map(|p| normalize_clean_path(&p))
            .collect(),
        ac6_roots,
        ac5_roots,
        status,
    })
}

/// Discovers ST official tools (`STM32CubeMX`, `STM32_Programmer_CLI`, `ExternalLoader`,
/// `ST-LINK_gdbserver`, and `SVD` folders) independently without inferring one from another.
pub fn discover_st_ecosystem(
    config: &UserToolsConfig,
    extra_search_dirs: &[PathBuf],
    include_system_common_dirs: bool,
    include_cmd_shims: bool,
    cancel: &CancelToken,
) -> StEcosystemReport {
    discover_st_ecosystem_filtered(
        config,
        extra_search_dirs,
        include_system_common_dirs,
        include_cmd_shims,
        None,
        cancel,
    )
}

pub fn discover_st_ecosystem_filtered(
    config: &UserToolsConfig,
    extra_search_dirs: &[PathBuf],
    include_system_common_dirs: bool,
    include_cmd_shims: bool,
    untrusted_workspace_root: Option<&Path>,
    cancel: &CancelToken,
) -> StEcosystemReport {
    let mut report = StEcosystemReport::default();
    let is_trusted_abs = |p: &Path| -> bool {
        p.is_absolute()
            && !untrusted_workspace_root.is_some_and(|u| super::path_is_inside_dir(p, u))
    };

    // Check explicit host_tools overrides first
    if let Some(mx_path) = config.configured_host_tool_path(pinara_core::HostToolKind::Stm32CubeMx)
        && is_trusted_abs(mx_path)
        && mx_path.is_file()
    {
        report.cube_mx = Some(DiscoveredPathAsset {
            path: normalize_clean_path(mx_path),
            version_hint: None,
        });
    }
    if let Some(cli_path) =
        config.configured_host_tool_path(pinara_core::HostToolKind::Stm32CubeProgrammerCli)
        && is_trusted_abs(cli_path)
        && cli_path.is_file()
    {
        let clean_cli = normalize_clean_path(cli_path);
        let loader_dir = config
            .host_tools
            .get(&pinara_core::HostToolKind::Stm32CubeProgrammerCli)
            .and_then(|ov| ov.external_loaders_dir.clone())
            .filter(|d| is_trusted_abs(d) && d.is_dir())
            .or_else(|| resolve_cube_programmer_loader_dir(&clean_cli))
            .map(|d| normalize_clean_path(&d));
        let loader_count = loader_dir
            .as_deref()
            .map(|d| count_files_with_ext(d, "stldr"))
            .unwrap_or(0);
        if let Some(ref dir) = loader_dir
            && loader_count > 0
        {
            report.external_loaders_dir = Some(DiscoveredDirAsset {
                path: dir.clone(),
                file_count: loader_count,
            });
        }
        report.cube_programmer_cli = Some(CubeProgrammerInstallation {
            executable: clean_cli,
            external_loaders_dir: loader_dir,
            external_loader_count: loader_count,
        });
    }
    if let Some(gdb_srv) =
        config.configured_host_tool_path(pinara_core::HostToolKind::StLinkGdbServer)
        && is_trusted_abs(gdb_srv)
        && gdb_srv.is_file()
    {
        report.stlink_gdbserver = Some(StLinkGdbServerInstallation {
            executable: normalize_clean_path(gdb_srv),
            cube_programmer_bin_dir: None,
        });
    }

    let mut search_roots: Vec<PathBuf> = Vec::new();
    let mut seen_roots = HashSet::new();
    let mut push_root = |p: PathBuf| {
        if is_trusted_abs(&p) && p.is_dir() {
            let clean = normalize_clean_path(&p);
            if seen_roots.insert(FilePathKey::from_path(&clean)) {
                search_roots.push(clean);
            }
        }
    };

    for raw_dir in &config.st_search_dirs {
        if !is_trusted_abs(raw_dir) {
            continue;
        }
        let dir = if raw_dir.is_file() {
            raw_dir.parent().map(Path::to_path_buf).unwrap_or_default()
        } else {
            raw_dir.clone()
        };
        push_root(dir.clone());
        // If user pointed directly at `<CubeProgrammer>\bin`, also inspect `<CubeProgrammer>`
        // so sibling `SVD` / `ExternalLoader` directories are picked up automatically.
        if dir
            .file_name()
            .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("bin"))
            && let Some(parent) = dir.parent()
        {
            push_root(parent.to_path_buf());
        }
    }
    for dir in extra_search_dirs {
        push_root(dir.clone());
    }

    if include_system_common_dirs {
        let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from);
        let program_files_x86 = std::env::var_os("ProgramFiles(x86)").map(PathBuf::from);
        let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);

        for pf in [program_files.as_deref(), program_files_x86.as_deref()]
            .into_iter()
            .flatten()
        {
            push_root(
                pf.join("STMicroelectronics")
                    .join("STM32Cube")
                    .join("STM32CubeMX"),
            );
            push_root(
                pf.join("STMicroelectronics")
                    .join("STM32Cube")
                    .join("STM32CubeProgrammer"),
            );
            push_root(pf.join("STMicroelectronics"));
            push_root(pf.join("STM32Cube"));
        }
        if let Some(lad) = local_app_data {
            push_root(lad.join("Programs").join("STMicroelectronics"));
            push_root(lad.join("Programs").join("STM32Cube"));
        }
        for drive in [
            r"C:\ST",
            r"D:\ST",
            r"E:\ST",
            r"C:\STM32Cube",
            r"D:\STM32Cube",
            r"E:\STM32Cube",
        ] {
            let st_dir = PathBuf::from(drive);
            if st_dir.is_dir() {
                push_root(st_dir.clone());
                if let Ok(entries) = std::fs::read_dir(&st_dir) {
                    for entry in entries.flatten().take(32) {
                        push_root(entry.path());
                    }
                }
            }
        }
    }

    let mut seen_svd_dirs = HashSet::new();

    for root in search_roots {
        if cancel.is_cancelled() {
            break;
        }
        scan_st_root_components(&root, include_cmd_shims, &mut report, &mut seen_svd_dirs);
        // Also inspect 1-2 shallow child directories (e.g. `STM32CubeCLT_1.18.0\*` or `STM32Cube\*`)
        if let Ok(children) = std::fs::read_dir(&root) {
            for child in children.flatten().take(32) {
                let cpath = child.path();
                if cpath.is_dir() {
                    scan_st_root_components(
                        &cpath,
                        include_cmd_shims,
                        &mut report,
                        &mut seen_svd_dirs,
                    );
                }
            }
        }
    }

    report
}

fn scan_st_root_components(
    dir: &Path,
    include_cmd_shims: bool,
    report: &mut StEcosystemReport,
    seen_svd_dirs: &mut HashSet<FilePathKey>,
) {
    // 1. STM32CubeMX (checked independently by file existence; NEVER spawned)
    if report.cube_mx.is_none() {
        for mx_dir in [dir.to_path_buf(), dir.join("STM32CubeMX")] {
            if let Some(exe) = find_executable_in_dir(&mx_dir, "STM32CubeMX", include_cmd_shims) {
                report.cube_mx = Some(DiscoveredPathAsset {
                    path: normalize_clean_path(&exe),
                    version_hint: None,
                });
                break;
            }
        }
    }

    // 2. STM32CubeProgrammer CLI (checked independently)
    for prog_bin in [
        dir.to_path_buf(),
        dir.join("bin"),
        dir.join("STM32CubeProgrammer").join("bin"),
    ] {
        if report.cube_programmer_cli.is_none()
            && let Some(cli) =
                find_executable_in_dir(&prog_bin, "STM32_Programmer_CLI", include_cmd_shims)
        {
            let clean_cli = normalize_clean_path(&cli);
            let loader_dir =
                resolve_cube_programmer_loader_dir(&clean_cli).map(|d| normalize_clean_path(&d));
            let loader_count = loader_dir
                .as_deref()
                .map(|d| count_files_with_ext(d, "stldr"))
                .unwrap_or(0);
            if report.external_loaders_dir.is_none()
                && let Some(ref ldir) = loader_dir
                && loader_count > 0
            {
                report.external_loaders_dir = Some(DiscoveredDirAsset {
                    path: ldir.clone(),
                    file_count: loader_count,
                });
            }
            report.cube_programmer_cli = Some(CubeProgrammerInstallation {
                executable: clean_cli,
                external_loaders_dir: loader_dir,
                external_loader_count: loader_count,
            });
        }

        // 3. ExternalLoader (.stldr) checked independently even if CLI binary was moved/absent
        if report.external_loaders_dir.is_none() {
            let mut ext_candidates =
                vec![prog_bin.join("ExternalLoader"), dir.join("ExternalLoader")];
            if let Some(parent) = prog_bin.parent() {
                ext_candidates.push(parent.join("ExternalLoader"));
            }
            for ext_dir in ext_candidates {
                if ext_dir.is_dir() {
                    let count = count_files_with_ext(&ext_dir, "stldr");
                    if count > 0 {
                        report.external_loaders_dir = Some(DiscoveredDirAsset {
                            path: normalize_clean_path(&ext_dir),
                            file_count: count,
                        });
                        break;
                    }
                }
            }
        }
    }

    // 4. ST-LINK_gdbserver (checked independently)
    if report.stlink_gdbserver.is_none() {
        for gdb_dir in [
            dir.to_path_buf(),
            dir.join("bin"),
            dir.join("STLink-gdb-server").join("bin"),
        ] {
            if let Some(exe) =
                find_executable_in_dir(&gdb_dir, "ST-LINK_gdbserver", include_cmd_shims)
            {
                let cube_bin = report
                    .cube_programmer_cli
                    .as_ref()
                    .and_then(|c| c.executable.parent().map(Path::to_path_buf));
                report.stlink_gdbserver = Some(StLinkGdbServerInstallation {
                    executable: normalize_clean_path(&exe),
                    cube_programmer_bin_dir: cube_bin,
                });
                break;
            }
        }
    }

    // 5. ST SVD directories (checked independently)
    for svd_dir in [
        dir.join("STMicroelectronics_CMSIS_SVD"),
        dir.join("Data").join("SVD"),
        dir.join("SVD"),
    ] {
        if svd_dir.is_dir() {
            let clean = normalize_clean_path(&svd_dir);
            if seen_svd_dirs.insert(FilePathKey::from_path(&clean)) {
                let count = count_files_with_ext(&clean, "svd");
                if count > 0 {
                    report.svd_dirs.push(DiscoveredDirAsset {
                        path: clean,
                        file_count: count,
                    });
                }
            }
        }
    }
    // Also check if `dir` itself is named `*SVD*` and directly holds `.svd` files.
    if dir
        .file_name()
        .is_some_and(|n| n.to_string_lossy().to_ascii_uppercase().contains("SVD"))
    {
        let clean = normalize_clean_path(dir);
        if seen_svd_dirs.insert(FilePathKey::from_path(&clean)) {
            let count = count_files_with_ext(&clean, "svd");
            if count > 0 {
                report.svd_dirs.push(DiscoveredDirAsset {
                    path: clean,
                    file_count: count,
                });
            }
        }
    }
}

/// Discovers candidate `(CompilerFamily, compiler_c_path, root_dir, ToolPathSource)` tuples for
/// Keil AC6 (`armclang`) and Keil AC5 (`armcc`) from `KeilMdkInstallation`, `manual_compiler_paths`,
/// and `extra_search_dirs`.
pub fn collect_keil_compiler_seeds(
    keil_mdk: Option<&KeilMdkInstallation>,
    config: &UserToolsConfig,
    extra_search_dirs: &[PathBuf],
    include_cmd_shims: bool,
) -> Vec<(
    CompilerFamily,
    PathBuf,
    PathBuf,
    pinara_core::ToolPathSource,
)> {
    collect_keil_compiler_seeds_filtered(
        keil_mdk,
        config,
        extra_search_dirs,
        include_cmd_shims,
        None,
    )
}

pub fn collect_keil_compiler_seeds_filtered(
    keil_mdk: Option<&KeilMdkInstallation>,
    config: &UserToolsConfig,
    extra_search_dirs: &[PathBuf],
    include_cmd_shims: bool,
    untrusted_workspace_root: Option<&Path>,
) -> Vec<(
    CompilerFamily,
    PathBuf,
    PathBuf,
    pinara_core::ToolPathSource,
)> {
    use pinara_core::ToolPathSource;
    let mut seeds = Vec::new();
    let mut seen = HashSet::new();
    let is_trusted_abs = |p: &Path| -> bool {
        p.is_absolute()
            && !untrusted_workspace_root.is_some_and(|u| super::path_is_inside_dir(p, u))
    };

    let mut push_seed =
        |family: CompilerFamily, exe: PathBuf, root: PathBuf, source: ToolPathSource| {
            if !is_trusted_abs(&exe) {
                return;
            }
            let clean_exe = normalize_clean_path(&exe);
            if !is_trusted_abs(&clean_exe) {
                return;
            }
            if seen.insert(FilePathKey::from_path(&clean_exe)) {
                seeds.push((family, clean_exe, normalize_clean_path(&root), source));
            }
        };

    // 1. User manual compiler paths (`tools.toml` `manual_compiler_paths`)
    for manual in &config.manual_compiler_paths {
        if !is_trusted_abs(manual) {
            continue;
        }
        if manual.is_file() {
            let fname = manual
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            let root = infer_compiler_root_from_exe(manual);
            if fname.starts_with("armclang") {
                push_seed(
                    CompilerFamily::KeilAc6,
                    manual.clone(),
                    root,
                    ToolPathSource::ConfiguredManual,
                );
            } else if fname.starts_with("armcc") {
                push_seed(
                    CompilerFamily::KeilAc5,
                    manual.clone(),
                    root,
                    ToolPathSource::ConfiguredManual,
                );
            }
        } else if manual.is_dir() {
            for candidate_dir in [manual.to_path_buf(), manual.join("bin")] {
                if let Some(exe) =
                    find_executable_in_dir(&candidate_dir, "armclang", include_cmd_shims)
                {
                    let root = infer_compiler_root_from_exe(&exe);
                    push_seed(
                        CompilerFamily::KeilAc6,
                        exe,
                        root,
                        ToolPathSource::ConfiguredManual,
                    );
                }
                if let Some(exe) =
                    find_executable_in_dir(&candidate_dir, "armcc", include_cmd_shims)
                {
                    let root = infer_compiler_root_from_exe(&exe);
                    push_seed(
                        CompilerFamily::KeilAc5,
                        exe,
                        root,
                        ToolPathSource::ConfiguredManual,
                    );
                }
            }
        }
    }

    // 2. Discovered Keil MDK `TOOLS.INI` / `<MDK_ROOT>\ARM\*` compilers
    if let Some(mdk) = keil_mdk {
        let src = match mdk.origin {
            KeilDiscoveryOrigin::UserConfigured => ToolPathSource::ConfiguredManual,
            KeilDiscoveryOrigin::ExtraSearchDir => ToolPathSource::ExtraSearchDir,
            KeilDiscoveryOrigin::WindowsRegistry | KeilDiscoveryOrigin::CommonInstallDir => {
                ToolPathSource::KeilToolsIni
            }
        };
        for ac6_root in &mdk.ac6_roots {
            if let Some(exe) =
                find_executable_in_dir(&ac6_root.join("bin"), "armclang", include_cmd_shims)
            {
                push_seed(CompilerFamily::KeilAc6, exe, ac6_root.clone(), src);
            }
        }
        for ac5_root in &mdk.ac5_roots {
            if let Some(exe) =
                find_executable_in_dir(&ac5_root.join("bin"), "armcc", include_cmd_shims)
            {
                push_seed(CompilerFamily::KeilAc5, exe, ac5_root.clone(), src);
            }
        }
    }

    // 3. Extra search dirs containing standalone Arm Compiler 5 / 6 folders
    for extra in extra_search_dirs {
        if !is_trusted_abs(extra) {
            continue;
        }
        for dir in [extra.to_path_buf(), extra.join("bin")] {
            if let Some(exe) = find_executable_in_dir(&dir, "armclang", include_cmd_shims) {
                let root = infer_compiler_root_from_exe(&exe);
                push_seed(
                    CompilerFamily::KeilAc6,
                    exe,
                    root,
                    ToolPathSource::ExtraSearchDir,
                );
            }
            if let Some(exe) = find_executable_in_dir(&dir, "armcc", include_cmd_shims) {
                let root = infer_compiler_root_from_exe(&exe);
                push_seed(
                    CompilerFamily::KeilAc5,
                    exe,
                    root,
                    ToolPathSource::ExtraSearchDir,
                );
            }
        }
    }

    seeds
}

pub fn infer_compiler_root_from_exe(exe: &Path) -> PathBuf {
    let Some(parent) = exe.parent() else {
        return exe.to_path_buf();
    };
    if parent
        .file_name()
        .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("bin"))
        && let Some(grand) = parent.parent()
    {
        return grand.to_path_buf();
    }
    parent.to_path_buf()
}

pub fn find_companion_binary(
    bin_dir: &Path,
    stem: &str,
    include_cmd_shims: bool,
) -> Option<PathBuf> {
    find_executable_in_dir(bin_dir, stem, include_cmd_shims).map(|p| normalize_clean_path(&p))
}

fn find_executable_in_dir(dir: &Path, stem: &str, include_cmd_shims: bool) -> Option<PathBuf> {
    if !dir.is_dir() {
        return None;
    }
    #[cfg(windows)]
    let candidates: &[String] = if include_cmd_shims {
        &[format!("{stem}.exe"), format!("{stem}.cmd")]
    } else {
        &[format!("{stem}.exe")]
    };
    #[cfg(not(windows))]
    let candidates: &[String] = if include_cmd_shims {
        &[stem.to_string(), format!("{stem}.cmd")]
    } else {
        &[stem.to_string()]
    };

    for name in candidates {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn find_case_insensitive_child(dir: &Path, target_name: &str) -> Option<PathBuf> {
    let direct = dir.join(target_name);
    if direct.exists() {
        return Some(direct);
    }
    let rd = std::fs::read_dir(dir).ok()?;
    for entry in rd.flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .eq_ignore_ascii_case(target_name)
        {
            return Some(entry.path());
        }
    }
    None
}

fn count_files_with_ext(dir: &Path, ext_expected: &str) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    rd.flatten()
        .filter(|entry| {
            entry
                .path()
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(ext_expected))
        })
        .count()
}

fn resolve_cube_programmer_loader_dir(cli_exe: &Path) -> Option<PathBuf> {
    let bin_dir = cli_exe.parent()?;
    let direct = bin_dir.join("ExternalLoader");
    if direct.is_dir() && count_files_with_ext(&direct, "stldr") > 0 {
        return Some(direct);
    }
    if let Some(parent) = bin_dir.parent() {
        let sibling = parent.join("ExternalLoader");
        if sibling.is_dir() && count_files_with_ext(&sibling, "stldr") > 0 {
            return Some(sibling);
        }
    }
    direct.is_dir().then_some(direct)
}

fn normalize_clean_path(path: &Path) -> PathBuf {
    if !path.is_absolute() {
        return strip_windows_verbatim_prefix(path);
    }
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    strip_windows_verbatim_prefix(&canonical)
}

/// Read-only Windows Registry lookup for `Keil\Products\MDK` `Path` (`KEY_READ` only).
/// Never queries or touches license values.
#[cfg(windows)]
fn query_keil_mdk_registry_roots() -> Vec<PathBuf> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt as _;
    use std::ptr::null_mut;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_EXPAND_SZ, REG_SZ, RegCloseKey,
        RegOpenKeyExW, RegQueryValueExW,
    };

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn read_reg_string(hive: HKEY, subkey: &str, value_name: &str) -> Option<String> {
        let sub_w = to_wide(subkey);
        let val_w = to_wide(value_name);
        let mut hkey: HKEY = null_mut();
        let status = unsafe { RegOpenKeyExW(hive, sub_w.as_ptr(), 0, KEY_READ, &raw mut hkey) };
        if status != 0 || hkey.is_null() {
            return None;
        }
        let mut val_type: u32 = 0;
        let mut byte_len: u32 = 0;
        let q1 = unsafe {
            RegQueryValueExW(
                hkey,
                val_w.as_ptr(),
                null_mut(),
                &raw mut val_type,
                null_mut(),
                &raw mut byte_len,
            )
        };
        if q1 != 0
            || (val_type != REG_SZ && val_type != REG_EXPAND_SZ)
            || byte_len == 0
            || byte_len > 8192
        {
            unsafe { RegCloseKey(hkey) };
            return None;
        }
        let u16_len = (byte_len as usize).div_ceil(2);
        let mut buf = vec![0u16; u16_len];
        let q2 = unsafe {
            RegQueryValueExW(
                hkey,
                val_w.as_ptr(),
                null_mut(),
                &raw mut val_type,
                buf.as_mut_ptr().cast(),
                &raw mut byte_len,
            )
        };
        unsafe { RegCloseKey(hkey) };
        if q2 != 0 {
            return None;
        }
        let actual_u16 = (byte_len as usize) / 2;
        let slice = &buf[..actual_u16.min(buf.len())];
        let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        let decoded = String::from_utf16_lossy(&slice[..end]).trim().to_string();
        (!decoded.is_empty()).then_some(decoded)
    }

    let mut out = Vec::new();
    for (hive, subkey) in [
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\WOW6432Node\Keil\Products\MDK",
        ),
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\Keil\Products\MDK"),
        (HKEY_CURRENT_USER, r"SOFTWARE\WOW6432Node\Keil\Products\MDK"),
        (HKEY_CURRENT_USER, r"SOFTWARE\Keil\Products\MDK"),
    ] {
        if let Some(raw_path) = read_reg_string(hive, subkey, "Path") {
            let cleaned = raw_path.trim_matches('"').trim();
            if !cleaned.is_empty() {
                out.push(PathBuf::from(cleaned));
            }
        }
    }
    out
}

#[cfg(not(windows))]
fn query_keil_mdk_registry_roots() -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_eco_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("pinara-eco-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp eco dir");
        dir
    }

    #[test]
    fn openocd_catalog_uses_only_target_scripts_in_the_bound_installation() {
        let root = unique_eco_dir("openocd-targets");
        let scripts = root.join("scripts");
        let target = scripts.join("target");
        std::fs::create_dir_all(target.join("directory.cfg")).unwrap();
        std::fs::create_dir_all(target.join("nordic")).unwrap();
        for file in [
            "stm32u5x.cfg",
            "rp2040.cfg",
            "nordic/nrf52.cfg",
            "test.tcl",
            "invalid;cmd.cfg",
        ] {
            std::fs::write(target.join(file), "").unwrap();
        }
        let installation = build_openocd_installation(
            &root.join("bin/openocd.exe"),
            "",
            &UserToolsConfig::default(),
        );
        assert_eq!(
            installation.target_scripts,
            [
                "target/nordic/nrf52.cfg",
                "target/rp2040.cfg",
                "target/stm32u5x.cfg"
            ]
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn discovers_mdk_537_ac6_without_ac5_and_independent_st_components_without_leaking_lic() {
        let base = unique_eco_dir("mdk537");
        let mdk_root = base.join("Keil_v5");
        let uv4_dir = mdk_root.join("UV4");
        let ac6_bin = mdk_root.join("ARM").join("ARMCLANG").join("bin");
        let rte_dir = base.join("ArmPacks");
        std::fs::create_dir_all(&uv4_dir).unwrap();
        std::fs::create_dir_all(&ac6_bin).unwrap();
        std::fs::create_dir_all(&rte_dir).unwrap();

        std::fs::write(uv4_dir.join("UV4.cmd"), "@echo off\r\n").unwrap();
        std::fs::write(
            ac6_bin.join("armclang.cmd"),
            "@echo off\r\necho Component: Arm Compiler for Embedded 6.22\r\n",
        )
        .unwrap();

        let tools_ini = format!(
            "[UV2]\r\nRTEPATH=\"{}\"\r\nLIC0=DO-NOT-READ-THIS-LICENSE-KEY\r\n[ARM]\r\nPATH=\"{}\"\r\nVERSION=5.40\r\n",
            rte_dir.display(),
            mdk_root.join("ARM").display()
        );
        std::fs::write(mdk_root.join("TOOLS.INI"), tools_ini).unwrap();

        // Create partial ST layout: CubeProgrammer CLI present WITHOUT ExternalLoader or CubeMX,
        // plus an independent SVD directory.
        let st_root = base.join("ST_Root");
        let prog_bin = st_root.join("STM32CubeProgrammer").join("bin");
        let svd_dir = st_root.join("STMicroelectronics_CMSIS_SVD");
        std::fs::create_dir_all(&prog_bin).unwrap();
        std::fs::create_dir_all(&svd_dir).unwrap();
        std::fs::write(
            prog_bin.join("STM32_Programmer_CLI.cmd"),
            "@echo off\r\necho STM32CubeProgrammer version: 2.21.0\r\n",
        )
        .unwrap();
        std::fs::write(svd_dir.join("STM32F103.svd"), "<device/>").unwrap();

        let cfg = UserToolsConfig {
            keil_mdk_root: Some(mdk_root.clone()),
            st_search_dirs: vec![st_root.clone()],
            ..Default::default()
        };

        let scan = discover_local_ecosystem_readonly_sync(
            &cfg,
            &EcosystemScanOptions {
                include_system_common_dirs: false,
                include_cmd_shims: true,
                extra_search_dirs: Vec::new(),
                pack_cache_dir: Some(base.join("pack_cache")),
                untrusted_workspace_root: None,
            },
            &CancelToken::new(),
        );

        let mdk = scan.keil_mdk.expect("must detect synthetic Keil MDK");
        assert_eq!(mdk.status, KeilMdkStatus::Ac6ReadyAc5Missing);
        assert_eq!(mdk.mdk_version.as_deref(), Some("5.40"));
        assert_eq!(mdk.ac6_roots.len(), 1);
        assert!(mdk.ac5_roots.is_empty());
        assert!(mdk.uv4_executable.is_some());
        assert!(!format!("{mdk:?}").contains("DO-NOT-READ-THIS-LICENSE-KEY"));

        // Verify independent ST component detection (no false inference)
        assert!(scan.st_ecosystem.cube_mx.is_none());
        assert!(scan.st_ecosystem.cube_programmer_cli.is_some());
        assert!(scan.st_ecosystem.external_loaders_dir.is_none());
        assert!(scan.st_ecosystem.stlink_gdbserver.is_none());
        assert_eq!(scan.st_ecosystem.svd_dirs.len(), 1);
        assert_eq!(scan.st_ecosystem.svd_dirs[0].file_count, 1);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    #[ignore = "requires baseline Keil/ST installations and a controlled host performance run"]
    fn real_host_readonly_ecosystem_discovery_completes_under_300ms() {
        let cfg = UserToolsConfig::default();
        let scan = discover_local_ecosystem_readonly_sync(
            &cfg,
            &EcosystemScanOptions::default(),
            &CancelToken::new(),
        );
        assert!(
            scan.duration_ms < 300,
            "expected local Keil/ST/CMSIS-Pack read-only scan < 300 ms, took {} ms",
            scan.duration_ms
        );

        let mdk = scan.keil_mdk.as_ref().expect("Keil MDK installation");
        assert!(mdk.uv4_executable.as_ref().is_some_and(|p| p.is_file()));
        assert!(!mdk.ac6_roots.is_empty(), "expected ARMCLANG detected");
        assert!(!mdk.ac5_roots.is_empty(), "expected AC5 detected");
        assert_eq!(mdk.status, KeilMdkStatus::ReadyBoth);
        assert!(!format!("{mdk:?}").contains("LIC0"));
        let f1 = scan
            .cmsis_packs
            .find_best_matching_pack("Keil", "STM32F1xx_DFP", Some("2.4"))
            .expect("Keil STM32F1xx_DFP 2.4");
        assert_eq!(f1.pack_id.version, "2.4.1");

        let cli = scan
            .st_ecosystem
            .cube_programmer_cli
            .as_ref()
            .expect("STM32CubeProgrammer CLI");
        assert!(cli.executable.is_file());
        assert!(
            cli.external_loader_count >= 90,
            "expected ExternalLoader .stldr files discovered, got {}",
            cli.external_loader_count
        );
        assert!(scan.st_ecosystem.external_loaders_dir.is_some());
        println!(
            "[host-eco-scan] duration_ms={} keil_status={:?} packs_total={} st_loaders={:?}",
            scan.duration_ms,
            scan.keil_mdk.as_ref().map(|k| k.status),
            scan.cmsis_packs.total_pack_count(),
            scan.st_ecosystem
                .cube_programmer_cli
                .as_ref()
                .map(|c| c.external_loader_count),
        );
    }
}
