use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use pinara_core::{
    BuildTargetIdentity, DerivedCompileCommandsSnapshot, DerivedCompileDatabasePlan, FilePathKey,
    KeilClangdDbInput, KeilCompilerKind, MakefileProject, PinaraError, ProcessRequest,
    ProviderToolchainPaths, TaskId, UvprojxProject, UvprojxTarget, build_keil_clangd_database,
    decode_uvprojx_xml_bytes, parse_keil_armcc_version_code, parse_makefile_bytes_with_options,
    parse_pdsc_device_compile_info, strip_windows_verbatim_prefix,
    try_build_makefile_clangd_database,
};

use crate::cmake::inspect_compile_commands_sync;
use crate::document_io::replace_file;
use crate::makefile::build_makefile_eval_options;
use crate::process::{CancelToken, ProcessRunner};

static DERIVED_DB_TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

struct DerivedDirPublishSlot {
    latest_allocated: AtomicU64,
    committed_lock: Mutex<u64>,
}

fn derived_dir_publish_slot(derived_dir: &Path) -> Arc<DerivedDirPublishSlot> {
    static REGISTRY: OnceLock<Mutex<HashMap<FilePathKey, Arc<DerivedDirPublishSlot>>>> =
        OnceLock::new();
    let key = FilePathKey::from_path(&strip_windows_verbatim_prefix(derived_dir));
    let map = REGISTRY.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(key)
        .or_insert_with(|| {
            Arc::new(DerivedDirPublishSlot {
                latest_allocated: AtomicU64::new(0),
                committed_lock: Mutex::new(0),
            })
        })
        .clone()
}

/// Allocates a strictly monotonic publication generation counter for `derived_dir` (`P2-6`).
///
/// Call synchronously when queuing a derived `compile_commands.json` task so an older slower task
/// targeting the same `.pinara/derived/<slug>` directory can never overwrite a newer task on disk.
pub fn next_derived_db_generation(derived_dir: &Path) -> u64 {
    let slot = derived_dir_publish_slot(derived_dir);
    slot.latest_allocated.fetch_add(1, Ordering::SeqCst) + 1
}

fn is_derived_db_generation_superseded(derived_dir: &Path, generation: u64) -> bool {
    let slot = derived_dir_publish_slot(derived_dir);
    generation < slot.latest_allocated.load(Ordering::SeqCst)
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct KeilVersionCacheKey {
    path_key: FilePathKey,
    compiler: KeilCompilerKind,
    modified: Option<SystemTime>,
    byte_len: u64,
}

/// Probes and caches `__ARMCC_VERSION` (`6MMpp00` / `5MMbbbb`) from a trusted local Keil compiler binary (`P2-5`).
pub async fn probe_keil_compiler_version_code_cached(
    compiler_exe: &Path,
    compiler: KeilCompilerKind,
) -> Option<u32> {
    static CACHE: OnceLock<Mutex<HashMap<KeilVersionCacheKey, Option<u32>>>> = OnceLock::new();
    let clean_exe = strip_windows_verbatim_prefix(compiler_exe);
    let meta = tokio::fs::metadata(&clean_exe).await.ok()?;
    if !meta.is_file() {
        return None;
    }
    let cache_key = KeilVersionCacheKey {
        path_key: FilePathKey::from_path(&clean_exe),
        compiler,
        modified: meta.modified().ok(),
        byte_len: meta.len(),
    };
    {
        let map = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        let guard = map.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&cached) = guard.get(&cache_key) {
            return cached;
        }
    }

    let flag_candidates: &[&str] = match compiler {
        KeilCompilerKind::Ac6 => &["--version", "--vsn"],
        KeilCompilerKind::Ac5 => &["--vsn", "--version"],
    };
    let cwd = clean_exe
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    let runner = ProcessRunner::new();
    let mut detected = None;

    for flag in flag_candidates {
        let req = ProcessRequest::new(TaskId(0), clean_exe.clone(), cwd.clone())
            .args(vec![OsString::from(flag)])
            .timeout(Some(Duration::from_secs(5)));
        let res = runner.run(req, CancelToken::new(), None).await;
        let mut combined = String::new();
        combined.push_str(&crate::platform::decode_process_output_mixed(&res.stdout));
        if !res.stderr.is_empty() {
            combined.push('\n');
            combined.push_str(&crate::platform::decode_process_output_mixed(&res.stderr));
        }
        if let Some(code) = parse_keil_armcc_version_code(&combined, compiler) {
            detected = Some(code);
            break;
        }
    }

    let map = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard.insert(cache_key, detected);
    detected
}

/// Computes the isolated `.pinara/derived/<slug>` directory for a `BuildTargetIdentity`.
pub fn derived_target_dir(workspace_root: &Path, identity: &BuildTargetIdentity) -> PathBuf {
    strip_windows_verbatim_prefix(workspace_root)
        .join(".pinara")
        .join("derived")
        .join(identity.derived_dir_slug())
}

/// Atomically writes a `DerivedCompileDatabasePlan` (`compile_commands.json` + optional AC5 shim)
/// into `.pinara/derived/<slug>/` and inspects the resulting compilation database (`L2-01`).
///
/// Must only be called after `WorkspaceTrustState::Trusted` is confirmed.
pub fn materialize_derived_clangd_database_sync(
    identity: BuildTargetIdentity,
    plan: &DerivedCompileDatabasePlan,
) -> Result<DerivedCompileCommandsSnapshot, PinaraError> {
    let generation = next_derived_db_generation(&plan.derived_dir);
    materialize_derived_clangd_database_versioned_sync(identity, plan, generation)
}

/// Serializes publication per `plan.derived_dir` and rejects superseded generations *before*
/// touching or replacing `compile_commands.json` on disk (`P2-6`).
pub fn materialize_derived_clangd_database_versioned_sync(
    identity: BuildTargetIdentity,
    plan: &DerivedCompileDatabasePlan,
    generation: u64,
) -> Result<DerivedCompileCommandsSnapshot, PinaraError> {
    let slot = derived_dir_publish_slot(&plan.derived_dir);
    let mut committed = slot
        .committed_lock
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let latest = slot.latest_allocated.load(Ordering::SeqCst);
    if generation < latest || generation <= *committed {
        return Err(PinaraError::Cancelled(format!(
            "superseded derived compile_commands.json generation {generation} (latest={latest}, committed={})",
            *committed
        )));
    }

    std::fs::create_dir_all(&plan.derived_dir).map_err(|source| PinaraError::FileIo {
        path: plan.derived_dir.clone(),
        source,
    })?;

    if let Some((shim_path, shim_contents)) = &plan.ac5_shim_file {
        write_derived_file_atomic(&plan.derived_dir, shim_path, shim_contents.as_bytes())?;
    }

    let json = plan.to_json_pretty().map_err(|err| {
        PinaraError::InvalidState(format!("serialize derived compile_commands.json: {err}"))
    })?;
    write_derived_file_atomic(
        &plan.derived_dir,
        &plan.compile_commands_path,
        json.as_bytes(),
    )?;

    *committed = generation;
    let compile_commands = inspect_compile_commands_sync(&plan.derived_dir);
    Ok(DerivedCompileCommandsSnapshot {
        target_identity: identity,
        origin: plan.origin,
        derived_dir: plan.derived_dir.clone(),
        compile_commands,
        query_drivers: plan.query_drivers.clone(),
    })
}

/// Generates and materializes `.pinara/derived/<slug>/compile_commands.json` for a Keil `.uvprojx` Target (`L2-01`).
pub async fn generate_keil_derived_clangd_db(
    workspace_root: PathBuf,
    project: UvprojxProject,
    target: UvprojxTarget,
    toolchains: ProviderToolchainPaths,
) -> Result<DerivedCompileCommandsSnapshot, PinaraError> {
    let clean_ws = strip_windows_verbatim_prefix(&workspace_root);
    let identity = BuildTargetIdentity::for_keil(&project.project_file, &target.target_name);
    let derived_dir = derived_target_dir(&clean_ws, &identity);
    let generation = next_derived_db_generation(&derived_dir);
    generate_keil_derived_clangd_db_versioned(
        workspace_root,
        project,
        target,
        toolchains,
        generation,
    )
    .await
}

/// Versioned Keil derived `compile_commands.json` generator with verified compiler `__ARMCC_VERSION` probing
/// and per-`derived_dir` serialized generation gating (`P2-5` & `P2-6`).
pub async fn generate_keil_derived_clangd_db_versioned(
    workspace_root: PathBuf,
    project: UvprojxProject,
    target: UvprojxTarget,
    toolchains: ProviderToolchainPaths,
    generation: u64,
) -> Result<DerivedCompileCommandsSnapshot, PinaraError> {
    let clean_ws = strip_windows_verbatim_prefix(&workspace_root);
    let identity = BuildTargetIdentity::for_keil(&project.project_file, &target.target_name);
    let derived_dir = derived_target_dir(&clean_ws, &identity);

    if is_derived_db_generation_superseded(&derived_dir, generation) {
        return Err(PinaraError::Cancelled(format!(
            "superseded derived compile_commands.json generation {generation}"
        )));
    }

    let pcc_hint = target.compiler_used_tag.as_deref();
    let selected_compiler_exe = match target.compiler {
        KeilCompilerKind::Ac5 => toolchains.effective_armcc(pcc_hint),
        KeilCompilerKind::Ac6 => toolchains.effective_armclang(pcc_hint),
    };
    let mut probed_version_code = toolchains.keil_version_code(target.compiler);
    if probed_version_code.is_none()
        && let Some(ref exe) = selected_compiler_exe
    {
        probed_version_code = probe_keil_compiler_version_code_cached(exe, target.compiler).await;
    }

    if is_derived_db_generation_superseded(&derived_dir, generation) {
        return Err(PinaraError::Cancelled(format!(
            "superseded derived compile_commands.json generation {generation}"
        )));
    }

    tokio::task::spawn_blocking(move || {
        let uvprojx_abs = clean_ws.join(&project.project_file);
        let uvprojx_dir = uvprojx_abs
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| clean_ws.clone());

        let pcc_hint = target.compiler_used_tag.as_deref();
        let sys_includes = match target.compiler {
            KeilCompilerKind::Ac5 => toolchains.ac5_system_include_dirs_with_hint(pcc_hint),
            KeilCompilerKind::Ac6 => toolchains.ac6_system_include_dirs_with_hint(pcc_hint),
        };
        let pack_roots = effective_cmsis_pack_roots(&toolchains);
        let mut pack_includes = Vec::new();
        let mut seen_includes = Vec::new();
        let mut device_defines = Vec::new();
        for root in &pack_roots {
            let (defines, headers) =
                resolve_cmsis_pack_device_compile_info_sync(Some(root), &target);
            for define in defines {
                if !device_defines.contains(&define) {
                    device_defines.push(define);
                }
            }
            for inc in resolve_cmsis_pack_include_dirs_sync(Some(root), &project, &target)
                .into_iter()
                .chain(headers)
            {
                let key = FilePathKey::from_path(&inc);
                if !seen_includes.contains(&key) {
                    seen_includes.push(key);
                    pack_includes.push(inc);
                }
            }
        }

        let plan = build_keil_clangd_database(KeilClangdDbInput {
            project: &project,
            target: &target,
            uvprojx_dir: &uvprojx_dir,
            derived_dir: &derived_dir,
            compiler_system_includes: &sys_includes,
            pack_include_dirs: &pack_includes,
            device_defines: &device_defines,
            probed_armcc_version_code: probed_version_code,
            enable_ac5_shim: true,
        });
        materialize_derived_clangd_database_versioned_sync(identity, &plan, generation)
    })
    .await
    .map_err(|err| PinaraError::InvalidState(err.to_string()))?
}

/// Generates and materializes `.pinara/derived/<slug>/compile_commands.json` for a `Makefile` project (`L2-01`).
pub async fn generate_makefile_derived_clangd_db(
    workspace_root: PathBuf,
    project: MakefileProject,
    goal: String,
    arm_gcc_executable: Option<PathBuf>,
) -> Result<DerivedCompileCommandsSnapshot, PinaraError> {
    generate_makefile_derived_clangd_db_with_vars(
        workspace_root,
        project,
        goal,
        arm_gcc_executable,
        BTreeMap::new(),
    )
    .await
}

/// Generates `.pinara/derived/<slug>/compile_commands.json` for a `Makefile` project binding the
/// exact same `GCC_PATH` and Make conditional variables (`DEBUG`, `OS`, etc.) as `run_makefile_build_pipeline`.
pub async fn generate_makefile_derived_clangd_db_with_vars(
    workspace_root: PathBuf,
    project: MakefileProject,
    goal: String,
    arm_gcc_executable: Option<PathBuf>,
    make_variables: BTreeMap<String, String>,
) -> Result<DerivedCompileCommandsSnapshot, PinaraError> {
    let clean_ws = strip_windows_verbatim_prefix(&workspace_root);
    let identity = BuildTargetIdentity::for_makefile(&project.project_file, &goal);
    let derived_dir = derived_target_dir(&clean_ws, &identity);
    let generation = next_derived_db_generation(&derived_dir);
    generate_makefile_derived_clangd_db_versioned(
        workspace_root,
        project,
        goal,
        arm_gcc_executable,
        make_variables,
        generation,
    )
    .await
}

/// Versioned `Makefile` derived `compile_commands.json` generator with per-`derived_dir` serialized gating (`P2-6`).
pub async fn generate_makefile_derived_clangd_db_versioned(
    workspace_root: PathBuf,
    project: MakefileProject,
    goal: String,
    arm_gcc_executable: Option<PathBuf>,
    make_variables: BTreeMap<String, String>,
    generation: u64,
) -> Result<DerivedCompileCommandsSnapshot, PinaraError> {
    let clean_ws = strip_windows_verbatim_prefix(&workspace_root);
    let identity = BuildTargetIdentity::for_makefile(&project.project_file, &goal);
    let derived_dir = derived_target_dir(&clean_ws, &identity);

    if is_derived_db_generation_superseded(&derived_dir, generation) {
        return Err(PinaraError::Cancelled(format!(
            "superseded derived compile_commands.json generation {generation}"
        )));
    }

    tokio::task::spawn_blocking(move || {
        let makefile_abs = clean_ws.join(&project.project_file);
        let makefile_dir = makefile_abs
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| clean_ws.clone());

        let tc = ProviderToolchainPaths {
            arm_gcc_executable: arm_gcc_executable.clone(),
            ..ProviderToolchainPaths::default()
        };
        let eval_opts = build_makefile_eval_options(&tc, &make_variables);
        let effective_project = if makefile_abs.is_file() {
            let bytes = std::fs::read(&makefile_abs).map_err(|source| PinaraError::FileIo {
                path: makefile_abs.clone(),
                source,
            })?;
            parse_makefile_bytes_with_options(&bytes, project.project_file.clone(), &eval_opts)
                .map_err(PinaraError::InvalidState)?
        } else {
            project
        };

        let effective_gcc = effective_project.resolve_effective_arm_gcc(
            &makefile_dir,
            arm_gcc_executable.as_deref(),
            std::env::var_os("GCC_PATH").as_deref(),
        );
        let plan = match try_build_makefile_clangd_database(
            &effective_project,
            &makefile_dir,
            &derived_dir,
            effective_gcc.as_deref(),
        ) {
            Ok(plan) => plan,
            Err(reason) => {
                let slot = derived_dir_publish_slot(&derived_dir);
                let committed = slot
                    .committed_lock
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let latest = slot.latest_allocated.load(Ordering::SeqCst);
                if generation >= latest && generation > *committed {
                    let _ = std::fs::remove_file(derived_dir.join("compile_commands.json"));
                }
                return Err(PinaraError::InvalidState(reason));
            }
        };
        materialize_derived_clangd_database_versioned_sync(identity, &plan, generation)
    })
    .await
    .map_err(|err| PinaraError::InvalidState(err.to_string()))?
}

/// Resolves all candidate read-only CMSIS-Pack root directories in priority order:
/// 1. Explicit `toolchains.cmsis_pack_root` from `.pinara/local.toml`;
/// 2. T2 `toolchains.discovered_pack_roots` (user roots -> `CMSIS_PACK_ROOT` -> `TOOLS.INI` `RTEPATH` -> `%LOCALAPPDATA%\Arm\Packs` -> `<MDK_ROOT>\ARM\Packs` / `PACK`);
/// 3. `CMSIS_PACK_ROOT` environment variable;
/// 4. `%LOCALAPPDATA%\Arm\Packs` if present;
/// 5. Sibling `<MDK_ROOT>\ARM\Packs` and `<MDK_ROOT>\ARM\PACK` inferred from `uv4_executable` / `armclang_executable` / `armcc_executable`.
pub fn effective_cmsis_pack_roots(toolchains: &ProviderToolchainPaths) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut seen = Vec::new();
    let mut push_root = |cand: &Path| {
        if cand.is_dir() {
            let clean = strip_windows_verbatim_prefix(cand);
            let key = FilePathKey::from_path(&clean);
            if !seen.contains(&key) {
                seen.push(key);
                roots.push(clean);
            }
        }
    };

    if let Some(explicit) = toolchains.cmsis_pack_root.as_deref() {
        push_root(explicit);
    }
    for root in &toolchains.discovered_pack_roots {
        push_root(root);
    }
    if let Some(env_root) = std::env::var_os("CMSIS_PACK_ROOT") {
        push_root(&PathBuf::from(env_root));
    }
    if let Some(local_app) = dirs::data_local_dir() {
        push_root(&local_app.join("Arm").join("Packs"));
    }
    if let Some(uv4) = toolchains.uv4_executable.as_ref()
        && let Some(mdk_root) = uv4.parent().and_then(Path::parent)
    {
        push_root(&mdk_root.join("ARM").join("Packs"));
        push_root(&mdk_root.join("ARM").join("PACK"));
    }
    for comp in [
        &toolchains.armclang_executable,
        &toolchains.armcc_executable,
    ] {
        if let Some(exe) = comp.as_ref()
            && let Some(arm_dir) = exe.parent().and_then(Path::parent).and_then(Path::parent)
        {
            push_root(&arm_dir.join("Packs"));
            push_root(&arm_dir.join("PACK"));
        }
    }
    roots
}

pub fn effective_cmsis_pack_root(toolchains: &ProviderToolchainPaths) -> Option<PathBuf> {
    effective_cmsis_pack_roots(toolchains).into_iter().next()
}

/// Lightweight read-only CMSIS-Pack include directory resolver for `<PackID>` and `<RTE>` packages.
/// Never modifies any Pack file and guards against path traversal.
pub fn resolve_cmsis_pack_include_dirs_sync(
    pack_root: Option<&Path>,
    project: &UvprojxProject,
    target: &UvprojxTarget,
) -> Vec<PathBuf> {
    let Some(root) = pack_root.filter(|p| p.is_dir()) else {
        return Vec::new();
    };
    let clean_root = strip_windows_verbatim_prefix(root);
    let mut dirs = Vec::new();
    let mut seen = Vec::new();
    let mut push_dir = |p: PathBuf| {
        if p.is_dir() {
            let clean = strip_windows_verbatim_prefix(&p);
            let key = FilePathKey::from_path(&clean);
            if !seen.contains(&key) {
                seen.push(key);
                dirs.push(clean);
            }
        }
    };

    // 1. ARM::CMSIS Core Include (`<root>/ARM/CMSIS/<ver>/CMSIS/Core/Include` or `CMSIS/Include`)
    if let Some(cmsis_ver_dir) = find_pack_version_dir(&clean_root, "ARM", "CMSIS", None) {
        push_dir(cmsis_ver_dir.join("CMSIS").join("Core").join("Include"));
        push_dir(cmsis_ver_dir.join("CMSIS").join("Include"));
    }

    // 2. Device DFP from `<PackID>` (e.g. `Keil.STM32F1xx_DFP.2.4.1`)
    if let Some(pack_id) = target.pack_id.as_deref()
        && let Some((vendor, name, ver)) = split_pack_id(pack_id)
        && let Some(dfp_dir) = find_pack_version_dir(&clean_root, vendor, name, ver)
    {
        collect_dfp_device_include_dirs(&dfp_dir, &mut push_dir);
    }

    // 3. Active `<RTE><components>` packages
    for comp in &project.rte_components {
        if !comp.is_active_for_target(&target.target_name) {
            continue;
        }
        if let (Some(vendor), Some(name)) =
            (comp.package_vendor.as_deref(), comp.package_name.as_deref())
            && let Some(pkg_dir) =
                find_pack_version_dir(&clean_root, vendor, name, comp.package_version.as_deref())
        {
            push_dir(pkg_dir.join("CMSIS").join("Core").join("Include"));
            collect_dfp_device_include_dirs(&pkg_dir, &mut push_dir);
        }
    }

    dirs
}

fn split_pack_id(pack_id: &str) -> Option<(&str, &str, Option<&str>)> {
    let mut parts = pack_id.trim().splitn(3, '.');
    let vendor = parts.next()?.trim();
    let name = parts.next()?.trim();
    if vendor.is_empty()
        || name.is_empty()
        || vendor.contains(['/', '\\'])
        || name.contains(['/', '\\'])
    {
        return None;
    }
    let ver = parts
        .next()
        .map(str::trim)
        .filter(|v| !v.is_empty() && !v.contains(['/', '\\']));
    Some((vendor, name, ver))
}

fn find_pack_version_dir(
    pack_root: &Path,
    vendor: &str,
    pack_name: &str,
    preferred_version: Option<&str>,
) -> Option<PathBuf> {
    let base = pack_root.join(vendor).join(pack_name);
    if !base.is_dir() {
        return None;
    }
    if let Some(ver) = preferred_version {
        let exact = base.join(ver);
        if exact.is_dir() {
            return Some(exact);
        }
    }
    let mut subdirs: Vec<PathBuf> = std::fs::read_dir(&base)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    subdirs.sort();
    subdirs.pop()
}

fn collect_dfp_device_include_dirs(dfp_dir: &Path, push_dir: &mut impl FnMut(PathBuf)) {
    // Common Keil STM32 DFP layouts:
    // - `<dfp>/Drivers/CMSIS/Device/ST/STM32F4xx/Include`
    // - `<dfp>/Device/Include`
    // - `<dfp>/Device/StdPeriph_Driver/inc`
    push_dir(dfp_dir.join("Device").join("Include"));
    push_dir(dfp_dir.join("Device").join("StdPeriph_Driver").join("inc"));
    let st_dev_root = dfp_dir
        .join("Drivers")
        .join("CMSIS")
        .join("Device")
        .join("ST");
    if let Ok(entries) = std::fs::read_dir(&st_dev_root) {
        for entry in entries.flatten() {
            let inc = entry.path().join("Include");
            if inc.is_dir() {
                push_dir(inc);
            }
        }
    }
}

/// Resolves implicit device preprocessor defines (e.g. `STM32F10X_MD`) and `<compile header="..."/>`
/// directories from the target `<PackID>` `.pdsc` manifest read-only.
pub fn resolve_cmsis_pack_device_compile_info_sync(
    pack_root: Option<&Path>,
    target: &UvprojxTarget,
) -> (Vec<String>, Vec<PathBuf>) {
    let Some(root) = pack_root.filter(|p| p.is_dir()) else {
        return (Vec::new(), Vec::new());
    };
    let Some(pack_id) = target.pack_id.as_deref() else {
        return (Vec::new(), Vec::new());
    };
    let Some((vendor, name, ver)) = split_pack_id(pack_id) else {
        return (Vec::new(), Vec::new());
    };
    let clean_root = strip_windows_verbatim_prefix(root);
    let Some(dfp_dir) = find_pack_version_dir(&clean_root, vendor, name, ver) else {
        return (Vec::new(), Vec::new());
    };

    let expected_pdsc = dfp_dir.join(format!("{vendor}.{name}.pdsc"));
    let pdsc_path = if expected_pdsc.is_file() {
        Some(expected_pdsc)
    } else {
        std::fs::read_dir(&dfp_dir).ok().and_then(|entries| {
            entries.flatten().map(|e| e.path()).find(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdsc"))
            })
        })
    };
    let Some(pdsc_file) = pdsc_path else {
        return (Vec::new(), Vec::new());
    };
    let Ok(bytes) = std::fs::read(&pdsc_file) else {
        return (Vec::new(), Vec::new());
    };
    let Ok(xml) = decode_uvprojx_xml_bytes(&bytes) else {
        return (Vec::new(), Vec::new());
    };
    let (defines, rel_dirs) = parse_pdsc_device_compile_info(&xml, &target.device);
    let abs_dirs = rel_dirs
        .into_iter()
        .map(|rel| strip_windows_verbatim_prefix(&dfp_dir.join(rel)))
        .filter(|p| p.is_dir())
        .collect();
    (defines, abs_dirs)
}

/// Resolves implicit device preprocessor defines (e.g. `STM32F10X_MD`) for `target.device` from its DFP `.pdsc`.
pub fn resolve_cmsis_pack_device_defines_sync(
    pack_root: Option<&Path>,
    target: &UvprojxTarget,
) -> Vec<String> {
    resolve_cmsis_pack_device_compile_info_sync(pack_root, target).0
}

fn write_derived_file_atomic(dir: &Path, dest: &Path, bytes: &[u8]) -> Result<(), PinaraError> {
    let seq = DERIVED_DB_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".pinara-derived-tmp-{}-{seq}", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&tmp)
        .map_err(|source| PinaraError::FileIo {
            path: tmp.clone(),
            source,
        })?;
    let res = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    res.and_then(|_| replace_file(&tmp, dest))
        .map_err(|source| {
            let _ = std::fs::remove_file(&tmp);
            PinaraError::FileIo {
                path: dest.to_path_buf(),
                source,
            }
        })
}
