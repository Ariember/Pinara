use std::path::{Path, PathBuf};

use pinara_core::{
    BuildProviderKind, BuildTargetIdentity, DerivedCompileCommandsSnapshot, DerivedDatabaseOrigin,
    DiscoveredProjectEntry, KeilCompilerKind, MakefileProject, PinaraError, ProjectConfig,
    ProjectLocalConfig, UvprojxProject, parse_makefile_bytes_with_options, parse_uvprojx_bytes,
    strip_windows_verbatim_prefix, validate_query_driver_path,
};

use crate::cmake::{
    CmakeToolchainResolveContext, CmakeWorkspaceInspection, ResolvedGnuToolchain, esp_idf::EspIdf,
    inspect_cmake_workspace_internal, inspect_compile_commands_sync,
    resolve_gnu_toolchain_for_configs,
};
use crate::lsp::derived_target_dir;
use crate::makefile::build_makefile_eval_options;
use crate::persistence::{LocalProjectConfigStore, ProjectConfigStore};
use crate::process::CancelToken;
use crate::workspace::discover_workspace_build_entries;

/// Unified strictly read-only inspection result for a workspace across CMake, ESP-IDF,
/// Keil `.uvprojx`, and embedded `Makefile` providers (`B2-01`, `B2-02`, `B2-04`, `L2-01`).
///
/// Never executes any external compiler/generator and never creates or modifies files on disk.
#[derive(Debug, Clone)]
pub struct WorkspaceProjectInspection {
    pub workspace_root: PathBuf,
    pub project_config: ProjectConfig,
    pub project_config_existed: bool,
    pub project_config_error: Option<String>,
    pub has_persisted_provider: bool,
    pub local_config: ProjectLocalConfig,
    pub local_config_existed: bool,
    pub local_config_error: Option<String>,
    pub discovered_entries: Vec<DiscoveredProjectEntry>,
    /// `None` when `ambiguous_entries` is true (multiple coexisting build systems without persisted user choice)
    /// or when the selected entry is unavailable or no build files exist in the workspace.
    pub active_entry: Option<DiscoveredProjectEntry>,
    /// `true` when 2+ build entries coexist and `.pinara/project.toml` has not explicitly chosen one (§3.1 #1).
    pub ambiguous_entries: bool,
    /// A previously selected entry is unavailable. Keep its selection until the user reselects.
    pub entry_selection_missing: bool,
    pub cmake: CmakeWorkspaceInspection,
    pub keil_project: Option<UvprojxProject>,
    pub keil_parse_error: Option<String>,
    pub selected_keil_target: Option<String>,
    pub makefile_project: Option<MakefileProject>,
    pub makefile_parse_error: Option<String>,
    pub selected_makefile_goal: Option<String>,
    /// Existing `.pinara/derived/<slug>/compile_commands.json` already on disk, if any.
    pub cached_derived_compile_db: Option<DerivedCompileCommandsSnapshot>,
    /// Existing database usable by the editor alone, without a File API reply.
    pub editor_compile_db: Option<pinara_core::CmakeCompileCommandsStatus>,
}

/// Performs a strictly read-only multi-provider workspace inspection:
/// 1. Loads `.pinara/project.toml` and `.pinara/local.toml` without creating or mutating files;
/// 2. Scans workspace build entries (`CMakeLists.txt`, `Makefile`, `*.uvprojx`);
/// 3. Resolves the active entry:
///    - Uses `explicit_entry_override` when supplied (e.g. direct `.uvprojx` / `Makefile` open);
///    - Otherwise uses persisted `.pinara/project.toml` provider + `project_file` if present;
///    - Otherwise selects the sole discovered entry when `discovered_entries.len() == 1`;
///    - Refuses to guess (`ambiguous_entries = true`, `active_entry = None`) when `>= 2` entries coexist!
/// 4. Parses the active CMake/ESP-IDF, Keil `.uvprojx`, or `Makefile` project and checks any existing
///    compilation database on disk.
pub async fn inspect_workspace_project_readonly(
    workspace_root: PathBuf,
    explicit_entry_override: Option<DiscoveredProjectEntry>,
    sdk: Option<&EspIdf>,
    cancel: CancelToken,
) -> Result<WorkspaceProjectInspection, PinaraError> {
    inspect_workspace_project_with_toolchain(
        workspace_root,
        explicit_entry_override,
        sdk,
        None,
        cancel,
    )
    .await
}

/// Read-only multi-provider workspace inspection aware of T2 `ResolvedGnuToolchain` environment
/// overrides and isolated CMake build directories (`T2-03` + `B2-01`).
pub async fn inspect_workspace_project_with_toolchain(
    workspace_root: PathBuf,
    explicit_entry_override: Option<DiscoveredProjectEntry>,
    sdk: Option<&EspIdf>,
    gnu_toolchain: Option<&ResolvedGnuToolchain>,
    cancel: CancelToken,
) -> Result<WorkspaceProjectInspection, PinaraError> {
    inspect_workspace_project_internal(
        workspace_root,
        explicit_entry_override,
        sdk,
        gnu_toolchain,
        None,
        cancel,
    )
    .await
}

/// Read-only multi-provider workspace inspection that loads `project.toml`, `local.toml`, and
/// `provider` FIRST before resolving the active Target's `ResolvedGnuToolchain` and expanding
/// `CMakePresets.json` (`P1-2` / `P2-6`).
pub async fn inspect_workspace_project_with_context(
    workspace_root: PathBuf,
    explicit_entry_override: Option<DiscoveredProjectEntry>,
    sdk: Option<&EspIdf>,
    resolve_ctx: CmakeToolchainResolveContext,
    cancel: CancelToken,
) -> Result<WorkspaceProjectInspection, PinaraError> {
    inspect_workspace_project_internal(
        workspace_root,
        explicit_entry_override,
        sdk,
        None,
        Some(resolve_ctx),
        cancel,
    )
    .await
}

async fn inspect_workspace_project_internal(
    workspace_root: PathBuf,
    explicit_entry_override: Option<DiscoveredProjectEntry>,
    sdk: Option<&EspIdf>,
    gnu_toolchain: Option<&ResolvedGnuToolchain>,
    resolve_ctx: Option<CmakeToolchainResolveContext>,
    cancel: CancelToken,
) -> Result<WorkspaceProjectInspection, PinaraError> {
    if cancel.is_cancelled() {
        return Err(PinaraError::Cancelled(
            pinara_core::tr!("engine.cmake.scan_cancelled").to_string(),
        ));
    }

    let clean_ws = strip_windows_verbatim_prefix(&workspace_root);
    let config_store = ProjectConfigStore::for_workspace(&clean_ws);
    let local_store = LocalProjectConfigStore::for_workspace(&clean_ws);

    let (mut project_config, project_config_existed, project_config_error, has_persisted_provider) =
        match config_store.load().await {
            Ok(loaded) => (
                loaded.config,
                loaded.existed_on_disk,
                None,
                loaded.existed_on_disk && loaded.has_build_provider,
            ),
            Err(err) => {
                let fallback_name = clean_ws
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "pinara-project".to_string());
                (
                    ProjectConfig::for_workspace_name(fallback_name),
                    config_store.config_path().is_file(),
                    Some(err.to_string()),
                    false,
                )
            }
        };

    let (mut local_config, local_config_existed, local_config_error) =
        match local_store.load().await {
            Ok(loaded) => (loaded.config, loaded.existed_on_disk, None),
            Err(err) => (
                ProjectLocalConfig::default(),
                local_store.config_path().is_file(),
                Some(err.to_string()),
            ),
        };
    let _ = project_config
        .build
        .migrate_legacy_toolchain_into(&mut local_config);

    if cancel.is_cancelled() {
        return Err(PinaraError::Cancelled(
            pinara_core::tr!("engine.cmake.scan_cancelled").to_string(),
        ));
    }

    let discovered_entries = discover_workspace_build_entries(&clean_ws).await;

    let was_esp_idf = project_config.build.is_esp_idf();
    let (mut active_entry, ambiguous_entries, entry_selection_missing) = resolve_active_entry(
        &clean_ws,
        &discovered_entries,
        explicit_entry_override,
        has_persisted_provider,
        &project_config,
    );
    if was_esp_idf
        && let Some(entry) = active_entry.as_mut()
        && entry.provider == BuildProviderKind::Cmake
    {
        entry.provider = BuildProviderKind::EspIdf;
    }

    if let Some(entry) = &active_entry {
        // Older project files omit the provider and still bind a CMake preset and target.
        let same_entry = project_config.build.provider_kind() == Some(entry.provider)
            && project_config
                .build
                .project_file
                .as_deref()
                .is_none_or(|file| entry.matches_project_file(Path::new(file)));
        if !same_entry
            || discovered_entries.len() > 1
            || !entry.matches_project_file(Path::new(entry.provider.default_project_file()))
        {
            project_config.build.set_provider_kind(entry.provider);
            project_config.build.project_file =
                Some(entry.project_file.to_string_lossy().replace('\\', "/"));
        }
        if !same_entry {
            project_config.build.configure_preset = None;
            project_config.build.target = None;
        }
    }

    let mut cmake = inspect_cmake_workspace_internal(
        clean_ws.clone(),
        sdk,
        gnu_toolchain,
        resolve_ctx.clone(),
        active_entry.as_ref().map(|entry| entry.provider),
        cancel.clone(),
    )
    .await?;
    if entry_selection_missing {
        cmake.effective_build_dir = None;
        cmake.cached_file_api = None;
    }

    let mut keil_project = None;
    let mut keil_parse_error = None;
    let mut selected_keil_target = (project_config.build.provider_kind()
        == Some(BuildProviderKind::KeilUvprojx))
    .then(|| project_config.build.target.clone())
    .flatten();
    let mut makefile_project = None;
    let mut makefile_parse_error = None;
    let mut selected_makefile_goal = (project_config.build.provider_kind()
        == Some(BuildProviderKind::Makefile))
    .then(|| project_config.build.target.clone())
    .flatten();
    let mut cached_derived_compile_db = None;

    if let Some(entry) = &active_entry {
        match entry.provider {
            BuildProviderKind::KeilUvprojx => {
                let rel = entry.project_file.clone();
                let abs = clean_ws.join(&rel);
                match tokio::fs::read(&abs).await {
                    Ok(bytes) => match parse_uvprojx_bytes(&bytes, rel.clone()) {
                        Ok(proj) => {
                            let chosen =
                                project_config.build.target.clone().or_else(|| {
                                    proj.default_target().map(|t| t.target_name.clone())
                                });
                            if let Some(target_name) = chosen.as_deref()
                                && let Some(target) = proj.find_target(target_name)
                            {
                                project_config.build.target = Some(target_name.to_string());
                                let identity = BuildTargetIdentity::for_keil(&rel, target_name);
                                let origin = match target.compiler {
                                    KeilCompilerKind::Ac5 => DerivedDatabaseOrigin::KeilAc5,
                                    KeilCompilerKind::Ac6 => DerivedDatabaseOrigin::KeilAc6,
                                };
                                cached_derived_compile_db = inspect_cached_derived_db(
                                    &clean_ws,
                                    identity,
                                    origin,
                                    Vec::new(),
                                );
                            }
                            selected_keil_target = chosen;
                            keil_project = Some(proj);
                        }
                        Err(err) => {
                            keil_parse_error = Some(err);
                        }
                    },
                    Err(err) => {
                        keil_parse_error = Some(err.to_string());
                    }
                }
            }
            BuildProviderKind::Makefile => {
                let rel = entry.project_file.clone();
                let abs = clean_ws.join(&rel);
                let make_dir = abs
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| clean_ws.clone());
                let make_toolchains = |goal: Option<&str>| {
                    let mut tc = local_config.toolchains.clone();
                    tc.arm_gcc_executable = goal
                        .and_then(|key| local_config.compiler_path_overrides.get(key))
                        .or_else(|| local_config.compiler_path_overrides.get("default"))
                        .cloned()
                        .or(tc.arm_gcc_executable)
                        .or_else(|| {
                            resolve_ctx.as_ref().and_then(|ctx| {
                                resolve_gnu_toolchain_for_configs(
                                    &project_config,
                                    &local_config,
                                    goal,
                                    ctx,
                                )
                                .profile
                                .map(|p| p.compiler_c)
                            })
                        });
                    tc
                };
                let prelim_tc = make_toolchains(project_config.build.target.as_deref());
                let eval_opts = build_makefile_eval_options(&prelim_tc, &Default::default());
                match tokio::fs::read(&abs).await {
                    Ok(bytes) => {
                        match parse_makefile_bytes_with_options(&bytes, rel.clone(), &eval_opts) {
                            Ok(proj) => {
                                let goal = project_config
                                    .build
                                    .target
                                    .clone()
                                    .unwrap_or_else(|| proj.default_goal().to_string());
                                let goal_tc = make_toolchains(Some(&goal));
                                project_config.build.target = Some(goal.clone());
                                if proj.goals.contains(&goal)
                                    && proj.derived_db_unavailable_reason.is_none()
                                {
                                    let identity = BuildTargetIdentity::for_makefile(&rel, &goal);
                                    let mut query_drivers = Vec::new();
                                    let effective_gcc = proj.resolve_effective_arm_gcc(
                                        &make_dir,
                                        goal_tc.arm_gcc_executable.as_deref(),
                                        std::env::var_os("GCC_PATH").as_deref(),
                                    );
                                    if let Some(gcc) = effective_gcc.as_deref()
                                        && let Ok(valid) = validate_query_driver_path(gcc)
                                    {
                                        query_drivers.push(PathBuf::from(valid));
                                    }
                                    cached_derived_compile_db = inspect_cached_derived_db(
                                        &clean_ws,
                                        identity,
                                        DerivedDatabaseOrigin::Makefile,
                                        query_drivers,
                                    );
                                }
                                selected_makefile_goal = Some(goal);
                                makefile_project = Some(proj);
                            }
                            Err(err) => {
                                makefile_parse_error = Some(err);
                            }
                        }
                    }
                    Err(err) => {
                        makefile_parse_error = Some(err.to_string());
                    }
                }
            }
            BuildProviderKind::Cmake | BuildProviderKind::EspIdf => {
                project_config.build.configure_preset = cmake.selected_preset.clone();
            }
        }
    }

    let mut editor_compile_db = None;
    if cmake.cached_file_api.is_none()
        && !ambiguous_entries
        && !entry_selection_missing
        && !matches!(
            active_entry.as_ref().map(|e| e.provider),
            Some(BuildProviderKind::KeilUvprojx | BuildProviderKind::Makefile)
        )
    {
        // IDE-specific build directories may differ from the one used by idf.py.
        let build = clean_ws.join("build");
        let selected = cmake.effective_build_dir.as_deref();
        for dir in selected.into_iter().chain(
            [clean_ws.as_path(), build.as_path()]
                .into_iter()
                .filter(|dir| Some(*dir) != selected),
        ) {
            if cancel.is_cancelled() {
                return Err(PinaraError::Cancelled(
                    pinara_core::tr!("engine.cmake.scan_cancelled").to_string(),
                ));
            }
            let db = crate::cmake::file_api::inspect_editor_database(
                dir,
                project_config.build.is_esp_idf(),
                sdk,
            );
            if db.is_ready_for_clangd() {
                editor_compile_db = Some(db);
                break;
            }
        }
    }

    Ok(WorkspaceProjectInspection {
        editor_compile_db,
        workspace_root: clean_ws,
        project_config,
        project_config_existed,
        project_config_error,
        has_persisted_provider,
        local_config,
        local_config_existed,
        local_config_error,
        discovered_entries,
        active_entry,
        ambiguous_entries,
        entry_selection_missing,
        cmake,
        keil_project,
        keil_parse_error,
        selected_keil_target,
        makefile_project,
        makefile_parse_error,
        selected_makefile_goal,
        cached_derived_compile_db,
    })
}

fn resolve_active_entry(
    workspace_root: &Path,
    discovered: &[DiscoveredProjectEntry],
    explicit_override: Option<DiscoveredProjectEntry>,
    has_persisted_provider: bool,
    config: &ProjectConfig,
) -> (Option<DiscoveredProjectEntry>, bool, bool) {
    if let Some(explicit) = explicit_override {
        if let Some(found) = discovered
            .iter()
            .find(|e| e.matches_entry(explicit.provider, &explicit.project_file))
        {
            return (Some(found.clone()), false, false);
        }
        // Match by normalized project file path so directly opening an ESP-IDF `CMakeLists.txt`
        // preserves the discovered `BuildProviderKind::EspIdf` instead of downgrading to plain CMake.
        if let Some(found_by_file) = discovered
            .iter()
            .find(|e| e.matches_project_file(&explicit.project_file))
        {
            return (Some(found_by_file.clone()), false, false);
        }
        if workspace_root.join(&explicit.project_file).is_file() {
            return (Some(explicit), false, false);
        }
        return (None, false, true);
    }

    if has_persisted_provider || config.build.project_file.is_some() {
        let Some(kind) = config.build.provider_kind() else {
            return (None, false, true);
        };
        let match_kind = if kind == BuildProviderKind::EspIdf {
            BuildProviderKind::Cmake
        } else {
            kind
        };
        if let Some(persisted_file) = config.build.project_file.as_deref() {
            let persisted_path = Path::new(persisted_file);
            if let Some(found) = discovered
                .iter()
                .find(|e| e.matches_entry(match_kind, persisted_path))
            {
                return (
                    Some(DiscoveredProjectEntry::new(
                        kind,
                        found.project_file.clone(),
                    )),
                    false,
                    false,
                );
            }
            if workspace_root.join(persisted_path).is_file() {
                return (
                    Some(DiscoveredProjectEntry::new(kind, persisted_path)),
                    false,
                    false,
                );
            }
            return (None, false, true);
        } else {
            let matching_kind: Vec<&DiscoveredProjectEntry> = discovered
                .iter()
                .filter(|e| e.provider == match_kind)
                .collect();
            if matching_kind.len() == 1 {
                return (
                    Some(DiscoveredProjectEntry::new(
                        kind,
                        matching_kind[0].project_file.clone(),
                    )),
                    false,
                    false,
                );
            }
            return (None, matching_kind.len() > 1, matching_kind.is_empty());
        }
    }

    match discovered.len() {
        0 => (None, false, false),
        1 => (Some(discovered[0].clone()), false, false),
        _ => (None, true, false),
    }
}

fn inspect_cached_derived_db(
    workspace_root: &Path,
    identity: BuildTargetIdentity,
    origin: DerivedDatabaseOrigin,
    query_drivers: Vec<PathBuf>,
) -> Option<DerivedCompileCommandsSnapshot> {
    let derived_dir = derived_target_dir(workspace_root, &identity);
    let status = inspect_compile_commands_sync(&derived_dir);
    status.exists.then_some(DerivedCompileCommandsSnapshot {
        target_identity: identity,
        origin,
        derived_dir,
        compile_commands: status,
        query_drivers,
    })
}
