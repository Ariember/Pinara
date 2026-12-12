pub mod build;
pub mod esp_idf;
pub mod file_api;
pub mod presets;

use esp_idf::EspIdf;
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pinara_core::{
    CmakeBuildPreset, CmakeConfigurePreset, CmakeFileApiSnapshot, CmakePresetCatalog,
    CmakeToolchainVerification, CmsisPackIndex, CompilerFamily, CompilerProfileSpec,
    DiagnosticCollection, FilePathKey, LocalProjectConfig, MinimalPresetSpec, PinaraError,
    ProcessOutputChunk, ProcessRequest, ProcessResult, ProjectConfig, TaskId, WorkspaceEpoch,
    WorkspaceId, resolve_target_toolchain_profile, sanitize_profile_slug,
    strip_windows_verbatim_prefix,
};
use tokio::sync::mpsc;

use crate::persistence::{LocalProjectConfigStore, ProjectConfigStore};
use crate::process::{CancelToken, ProcessRunner};

pub use build::{
    BuildDirGuard, BuildDirLockRegistry, BuildEvent, BuildLogBatch, BuildLogChunk, BuildRunOutcome,
    CmakeBuildRequest, DEFAULT_CMAKE_BUILD_TIMEOUT, DEFAULT_LOG_BATCH_INTERVAL,
    DEFAULT_LOG_BATCH_MAX_CHUNKS, assess_configure_necessity_sync,
    assess_configure_necessity_with_toolchain_sync, build_cmake_build_args,
    extract_and_resolve_diagnostics, run_cmake_build_pipeline,
};
pub use file_api::{
    inspect_compile_commands_sync, read_file_api_reply, read_file_api_reply_sync,
    write_file_api_query,
};
pub use presets::{
    BridgeUserPresetSpec, load_cmake_presets, load_cmake_presets_sync,
    load_cmake_presets_sync_with_env, load_cmake_presets_with_env, preview_minimal_presets,
    preview_user_bridge_preset, write_minimal_presets_atomic, write_user_bridge_preset_atomic,
};

/// Default timeout for CMake configure invoked via B-01 File API refresh.
pub const DEFAULT_CMAKE_CONFIGURE_TIMEOUT: Duration = Duration::from_secs(120);

/// Controls how `ResolvedGnuToolchain` isolates CMake build directories across compiler profiles (`T2-03`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BuildDirIsolationPolicy {
    /// Isolates `build/<preset>-<profile_id>` automatically when `<base_binary_dir>/CMakeCache.txt`
    /// already points to a different compiler, keeping clean `build/<preset>` on single-toolchain setups.
    #[default]
    Auto,
    /// Always uses an isolated `build/<preset>-<profile_id>` directory when `profile` is present.
    AlwaysIsolate,
    /// Never rewrites `preset.binary_dir`.
    PreserveBase,
}

/// Deterministic GNU build environment & directory isolation spec (`T2-03` §2.2).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ResolvedGnuToolchain {
    pub profile: Option<CompilerProfileSpec>,
    pub ninja_executable: Option<PathBuf>,
    pub isolation_policy: BuildDirIsolationPolicy,
    /// Optional base environment map (used by deterministic hermetic tests to simulate a conflicting
    /// host `PATH` without mutating process-global environment variables).
    pub base_env_override: Option<BTreeMap<String, String>>,
    /// Populated when `.pinara/local.toml` explicitly pinned a `profile_id` that is missing locally,
    /// ensuring configure/build fails explicitly rather than silently using another compiler (`T2-01`/`T2-03`).
    pub missing_pinned_profile_error: Option<String>,
}

/// Optional test/diagnostic reader hook for `CMakeCache.txt` reads during build-directory resolution (`P2-6`).
pub type CmakeCacheReaderHook = Arc<dyn Fn(&Path) -> std::io::Result<String> + Send + Sync>;

static CMAKE_CACHE_READER_HOOK: Mutex<Option<CmakeCacheReaderHook>> = Mutex::new(None);

pub fn set_cmake_cache_reader_hook(hook: Option<CmakeCacheReaderHook>) {
    *CMAKE_CACHE_READER_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = hook;
}

pub(crate) fn read_cmake_cache_text(cache_path: &Path) -> std::io::Result<String> {
    let maybe_hook = CMAKE_CACHE_READER_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    match maybe_hook {
        Some(hook) => hook(cache_path),
        None => std::fs::read_to_string(cache_path),
    }
}

impl ResolvedGnuToolchain {
    pub fn new(
        profile: Option<CompilerProfileSpec>,
        ninja_executable: Option<PathBuf>,
        isolation_policy: BuildDirIsolationPolicy,
    ) -> Self {
        Self {
            profile,
            ninja_executable,
            isolation_policy,
            base_env_override: None,
            missing_pinned_profile_error: None,
        }
    }

    pub fn with_base_env(mut self, env: BTreeMap<String, String>) -> Self {
        self.base_env_override = Some(env);
        self
    }

    pub fn with_missing_pinned_profile_error(mut self, err: Option<String>) -> Self {
        self.missing_pinned_profile_error = err;
        self
    }

    /// Produces the exact deterministic environment dictionary shared between `presets.rs`
    /// (`$env{...}` expansion) and CMake child processes (`ProcessRequest::environment_overrides`).
    ///
    /// Places the selected `ArmGnu` Profile's `bin` directory FIRST and `Ninja`'s directory SECOND
    /// on `PATH`, ahead of any pre-existing host `PATH` entries.
    pub fn effective_environment_map(&self) -> BTreeMap<String, String> {
        let mut base: BTreeMap<String, String> = match &self.base_env_override {
            Some(custom) => custom.clone(),
            None => std::env::vars().collect(),
        };

        let existing_path_val = base
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
            .map(|(_, v)| OsString::from(v))
            .unwrap_or_default();

        let mut ordered_dirs: Vec<PathBuf> = Vec::new();
        let mut seen = HashSet::new();
        let mut push_dir = |dir: &Path| {
            let clean = strip_windows_verbatim_prefix(dir);
            if !clean.as_os_str().is_empty() && seen.insert(FilePathKey::from_path(&clean)) {
                ordered_dirs.push(clean);
            }
        };

        if let Some(bin_dir) = self.profile.as_ref().and_then(CompilerProfileSpec::bin_dir) {
            push_dir(bin_dir);
        }
        if let Some(ninja_dir) = self.ninja_executable.as_deref().and_then(Path::parent) {
            push_dir(ninja_dir);
        }
        for dir in std::env::split_paths(&existing_path_val) {
            if !dir.as_os_str().is_empty() {
                push_dir(&dir);
            }
        }

        if let Ok(joined) = std::env::join_paths(&ordered_dirs) {
            let keys_to_remove: Vec<String> = base
                .keys()
                .filter(|k| k.eq_ignore_ascii_case("PATH"))
                .cloned()
                .collect();
            for k in keys_to_remove {
                base.remove(&k);
            }
            base.insert("PATH".to_string(), joined.to_string_lossy().into_owned());
        }

        if let Some(ninja) = &self.ninja_executable {
            let clean_ninja = strip_windows_verbatim_prefix(ninja);
            base.insert(
                "CMAKE_MAKE_PROGRAM".to_string(),
                clean_ninja.to_string_lossy().into_owned(),
            );
        }
        if let Some(prof) = &self.profile {
            base.insert(
                "PINARA_TOOLCHAIN_PROFILE".to_string(),
                prof.profile_id.clone(),
            );
            let clean_cc = strip_windows_verbatim_prefix(&prof.compiler_c)
                .to_string_lossy()
                .into_owned();
            base.insert("CC".to_string(), clean_cc.clone());
            base.insert("ASM".to_string(), clean_cc);
            if let Some(cxx) = &prof.compiler_cxx {
                base.insert(
                    "CXX".to_string(),
                    strip_windows_verbatim_prefix(cxx)
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }

        base
    }

    pub fn apply_to_process_request(&self, request: &mut ProcessRequest) {
        let env_map = self.effective_environment_map();
        if self.base_env_override.is_some() {
            for (k, v) in env_map {
                remove_case_insensitive_os_key(&mut request.environment_overrides, &k);
                request
                    .environment_overrides
                    .insert(OsString::from(k), OsString::from(v));
            }
            return;
        }

        for key in [
            "PATH",
            "CMAKE_MAKE_PROGRAM",
            "PINARA_TOOLCHAIN_PROFILE",
            "CC",
            "CXX",
            "ASM",
        ] {
            if let Some(val) = env_map.get(key) {
                remove_case_insensitive_os_key(&mut request.environment_overrides, key);
                request
                    .environment_overrides
                    .insert(OsString::from(key), OsString::from(val));
            }
        }
    }

    /// Applies resolved `buildPreset` (and inherited `configurePreset`) environment variables
    /// for isolated `cmake --build <dir>` runs while preserving the locked GNU compiler and Ninja
    /// ahead of any preset `PATH` so sub-builds / `ExternalProject` keep the selected toolchain (`P2-2`).
    pub fn apply_with_preset_environment(
        &self,
        request: &mut ProcessRequest,
        preset_env: &BTreeMap<String, Option<String>>,
    ) {
        self.apply_to_process_request(request);
        apply_preset_env_entries_to_request(request, preset_env);

        let env_map = self.effective_environment_map();

        // Ensure locked compiler `bin` + Ninja directory remain first on `PATH` while preserving
        // any extra directories introduced by `preset_env`'s `PATH`.
        let preset_path = request
            .environment_overrides
            .iter()
            .find(|(k, _)| k.to_string_lossy().eq_ignore_ascii_case("PATH"))
            .map(|(_, v)| v.clone())
            .or_else(|| env_map.get("PATH").map(OsString::from))
            .unwrap_or_default();

        let mut ordered_dirs: Vec<PathBuf> = Vec::new();
        let mut seen = HashSet::new();
        let mut push_dir = |dir: &Path| {
            let clean = strip_windows_verbatim_prefix(dir);
            if !clean.as_os_str().is_empty() && seen.insert(FilePathKey::from_path(&clean)) {
                ordered_dirs.push(clean);
            }
        };
        if let Some(bin_dir) = self.profile.as_ref().and_then(CompilerProfileSpec::bin_dir) {
            push_dir(bin_dir);
        }
        if let Some(ninja_dir) = self.ninja_executable.as_deref().and_then(Path::parent) {
            push_dir(ninja_dir);
        }
        for dir in std::env::split_paths(&preset_path) {
            if !dir.as_os_str().is_empty() {
                push_dir(&dir);
            }
        }
        if let Ok(joined) = std::env::join_paths(&ordered_dirs) {
            remove_case_insensitive_os_vec(&mut request.environment_removals, "PATH");
            remove_case_insensitive_os_key(&mut request.environment_overrides, "PATH");
            request
                .environment_overrides
                .insert(OsString::from("PATH"), joined);
        }

        for key in [
            "CMAKE_MAKE_PROGRAM",
            "PINARA_TOOLCHAIN_PROFILE",
            "CC",
            "CXX",
            "ASM",
        ] {
            if let Some(val) = env_map.get(key) {
                remove_case_insensitive_os_vec(&mut request.environment_removals, key);
                remove_case_insensitive_os_key(&mut request.environment_overrides, key);
                request
                    .environment_overrides
                    .insert(OsString::from(key), OsString::from(val));
            }
        }
    }

    /// Computes the effective build directory for `preset`, isolating to `build/<preset>-<profile_id>`
    /// when `AlwaysIsolate` is active or when `Auto` detects a `CMakeCache.txt` from another compiler.
    pub fn resolve_effective_build_dir(&self, preset: &CmakeConfigurePreset) -> Option<PathBuf> {
        let base = preset.binary_dir.as_ref()?;
        let Some(prof) = &self.profile else {
            return Some(base.clone());
        };
        match self.isolation_policy {
            BuildDirIsolationPolicy::PreserveBase => Some(base.clone()),
            BuildDirIsolationPolicy::AlwaysIsolate => Some(isolated_build_dir_for_profile(
                base,
                &preset.name,
                &prof.profile_id,
            )),
            BuildDirIsolationPolicy::Auto => {
                if cache_has_different_c_compiler(base, &prof.compiler_c) {
                    Some(isolated_build_dir_for_profile(
                        base,
                        &preset.name,
                        &prof.profile_id,
                    ))
                } else {
                    Some(base.clone())
                }
            }
        }
    }
}

fn remove_case_insensitive_os_key(map: &mut BTreeMap<OsString, OsString>, key: &str) {
    let stale: Vec<OsString> = map
        .keys()
        .filter(|k| k.to_string_lossy().eq_ignore_ascii_case(key))
        .cloned()
        .collect();
    for k in stale {
        map.remove(&k);
    }
}

fn remove_case_insensitive_os_vec(vec: &mut Vec<OsString>, key: &str) {
    vec.retain(|k| !k.to_string_lossy().eq_ignore_ascii_case(key));
}

pub(crate) fn apply_preset_env_entries_to_request(
    request: &mut ProcessRequest,
    preset_env: &BTreeMap<String, Option<String>>,
) {
    for (k, opt_val) in preset_env {
        match opt_val {
            Some(val) => {
                remove_case_insensitive_os_vec(&mut request.environment_removals, k);
                remove_case_insensitive_os_key(&mut request.environment_overrides, k);
                request
                    .environment_overrides
                    .insert(OsString::from(k), OsString::from(val));
            }
            None => {
                remove_case_insensitive_os_key(&mut request.environment_overrides, k);
                if !request
                    .environment_removals
                    .iter()
                    .any(|ek| ek.to_string_lossy().eq_ignore_ascii_case(k))
                {
                    request.environment_removals.push(OsString::from(k));
                }
            }
        }
    }
}

fn cache_has_different_c_compiler(build_dir: &Path, expected_compiler_c: &Path) -> bool {
    let cache_path = build_dir.join("CMakeCache.txt");
    let Ok(raw) = read_cmake_cache_text(&cache_path) else {
        return false;
    };
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(rhs) = trimmed
            .strip_prefix("CMAKE_C_COMPILER:FILEPATH=")
            .or_else(|| trimmed.strip_prefix("CMAKE_C_COMPILER:STRING="))
            .or_else(|| trimmed.strip_prefix("CMAKE_C_COMPILER="))
        {
            let cached = rhs.trim();
            if !cached.is_empty() {
                let normalized = if cfg!(windows) {
                    cached.replace('/', "\\")
                } else {
                    cached.to_string()
                };
                return FilePathKey::from_path(Path::new(&normalized))
                    != FilePathKey::from_path(expected_compiler_c);
            }
        }
    }
    false
}

/// Computes an isolated build directory path (`build/<preset>-<profile_id>`) kept inside `build/`.
pub fn isolated_build_dir_for_profile(
    base_binary_dir: &Path,
    preset_name: &str,
    profile_id: &str,
) -> PathBuf {
    let clean_base = strip_windows_verbatim_prefix(base_binary_dir);
    let slug = sanitize_profile_slug(profile_id);
    if slug.is_empty() {
        return clean_base;
    }
    let suffix = format!("-{slug}");
    let leaf = clean_base
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if leaf.to_ascii_lowercase().ends_with(&suffix) {
        return clean_base;
    }
    if leaf.eq_ignore_ascii_case("build") {
        let clean_preset = sanitize_profile_slug(preset_name);
        let sub = if clean_preset.is_empty() {
            slug
        } else {
            format!("{preset_name}-{slug}")
        };
        return clean_base.join(sub);
    }
    match clean_base.parent() {
        Some(parent) if !leaf.is_empty() => parent.join(format!("{leaf}-{slug}")),
        _ => clean_base.join(slug),
    }
}

#[derive(Debug, Clone)]
pub enum BuildFrontend {
    Cmake(PathBuf),
    CmakeManaged {
        executable: PathBuf,
        toolchain: Box<ResolvedGnuToolchain>,
    },
    EspIdf(EspIdf),
}

impl From<PathBuf> for BuildFrontend {
    fn from(path: PathBuf) -> Self {
        Self::Cmake(path)
    }
}

impl BuildFrontend {
    pub fn cmake_with_toolchain(executable: PathBuf, toolchain: ResolvedGnuToolchain) -> Self {
        Self::CmakeManaged {
            executable,
            toolchain: Box::new(toolchain),
        }
    }

    pub fn gnu_toolchain(&self) -> Option<&ResolvedGnuToolchain> {
        match self {
            Self::CmakeManaged { toolchain, .. } => Some(toolchain),
            _ => None,
        }
    }

    pub fn configure_timeout(&self) -> Duration {
        match self {
            Self::Cmake(_) | Self::CmakeManaged { .. } => DEFAULT_CMAKE_CONFIGURE_TIMEOUT,
            // ESP-IDF may initialize SDK submodules on the first configure.
            Self::EspIdf(_) => DEFAULT_CMAKE_BUILD_TIMEOUT,
        }
    }

    pub fn effective_build_dir(&self, preset: &CmakeConfigurePreset) -> Option<PathBuf> {
        match self {
            Self::CmakeManaged { toolchain, .. } => toolchain.resolve_effective_build_dir(preset),
            Self::Cmake(_) | Self::EspIdf(_) => preset.binary_dir.clone(),
        }
    }

    pub(crate) fn apply_environment(&self, request: &mut ProcessRequest) {
        match self {
            Self::Cmake(_) => {}
            Self::CmakeManaged { toolchain, .. } => {
                toolchain.apply_to_process_request(request);
            }
            Self::EspIdf(sdk) => {
                sdk.apply_environment(request);
            }
        }
    }

    pub(crate) fn executable(&self) -> &Path {
        match self {
            Self::Cmake(path)
            | Self::CmakeManaged {
                executable: path, ..
            } => path,
            Self::EspIdf(idf) => idf.python(),
        }
    }

    pub(crate) fn configure_args(
        &self,
        preset: &CmakeConfigurePreset,
        build_dir: &Path,
    ) -> Vec<OsString> {
        match self {
            Self::Cmake(_) => vec![
                "--preset".into(),
                preset.name.as_str().into(),
                format!("-D{}:INTERNAL={}", build::PRESET_CACHE_KEY, preset.name).into(),
            ],
            Self::CmakeManaged { toolchain, .. } => {
                let mut args: Vec<OsString> = vec!["--preset".into(), preset.name.as_str().into()];
                args.push(format!("-D{}:INTERNAL={}", build::PRESET_CACHE_KEY, preset.name).into());

                // Pass explicit `-B <build_dir>` when isolated build directory differs from preset's binaryDir.
                let is_isolated = preset.binary_dir.as_ref().is_none_or(|orig| {
                    FilePathKey::from_path(orig) != FilePathKey::from_path(build_dir)
                });
                if is_isolated {
                    args.push("-B".into());
                    args.push(build_dir.as_os_str().to_os_string());
                }

                if toolchain.profile.is_some() || toolchain.ninja_executable.is_some() {
                    args.push("--no-warn-unused-cli".into());
                }

                // Pin the selected compiler suite identity at configure time so Preset `PATH` or
                // bare `arm-none-eabi-gcc` toolchain files resolve deterministically to the chosen
                // profile (`T2-03` P1-3).
                if let Some(prof) = &toolchain.profile {
                    let mut prog_dirs: Vec<String> = Vec::new();
                    if let Some(bin_dir) = prof.bin_dir() {
                        prog_dirs.push(
                            strip_windows_verbatim_prefix(bin_dir)
                                .to_string_lossy()
                                .replace('\\', "/"),
                        );
                    }
                    if let Some(ninja_dir) =
                        toolchain.ninja_executable.as_deref().and_then(Path::parent)
                    {
                        let p = strip_windows_verbatim_prefix(ninja_dir)
                            .to_string_lossy()
                            .replace('\\', "/");
                        if !prog_dirs.iter().any(|d| d.eq_ignore_ascii_case(&p)) {
                            prog_dirs.push(p);
                        }
                    }
                    if !prog_dirs.is_empty() {
                        args.push(OsString::from(format!(
                            "-DCMAKE_PROGRAM_PATH:PATH={}",
                            prog_dirs.join(";")
                        )));
                    }

                    let posix_cc = strip_windows_verbatim_prefix(&prof.compiler_c)
                        .to_string_lossy()
                        .replace('\\', "/");
                    args.push(OsString::from(format!(
                        "-DCMAKE_C_COMPILER:FILEPATH={posix_cc}"
                    )));
                    if let Some(cxx) = &prof.compiler_cxx {
                        let posix_cxx = strip_windows_verbatim_prefix(cxx)
                            .to_string_lossy()
                            .replace('\\', "/");
                        args.push(OsString::from(format!(
                            "-DCMAKE_CXX_COMPILER:FILEPATH={posix_cxx}"
                        )));
                    }
                    let preset_uses_profile_as = preset
                        .cache_variables
                        .get("CMAKE_ASM_COMPILER")
                        .and_then(|v| v.value.as_deref())
                        .is_some_and(|raw| {
                            let norm = if cfg!(windows) {
                                raw.replace('/', "\\")
                            } else {
                                raw.to_string()
                            };
                            FilePathKey::from_path(Path::new(&norm))
                                == FilePathKey::from_path(&prof.assembler)
                        });
                    let posix_asm = if preset_uses_profile_as {
                        strip_windows_verbatim_prefix(&prof.assembler)
                            .to_string_lossy()
                            .replace('\\', "/")
                    } else {
                        posix_cc
                    };
                    args.push(OsString::from(format!(
                        "-DCMAKE_ASM_COMPILER:FILEPATH={posix_asm}"
                    )));
                }

                // Explicitly pin `CMAKE_MAKE_PROGRAM` on initial configure or when Ninja path drifted (`T2-03` §2.2 item 3).
                let is_ninja = preset
                    .generator
                    .as_deref()
                    .is_none_or(|g| g.to_ascii_lowercase().contains("ninja"));
                if is_ninja
                    && let Some(ninja) = &toolchain.ninja_executable
                    && should_pin_make_program_arg(build_dir, ninja)
                {
                    let posix_ninja = strip_windows_verbatim_prefix(ninja)
                        .to_string_lossy()
                        .replace('\\', "/");
                    args.push(OsString::from(format!(
                        "-DCMAKE_MAKE_PROGRAM:FILEPATH={posix_ninja}"
                    )));
                }

                args
            }
            Self::EspIdf(idf) => idf.args(
                build_dir,
                &[
                    "-DCMAKE_EXPORT_COMPILE_COMMANDS=ON",
                    &format!("-D{}:INTERNAL={}", build::PRESET_CACHE_KEY, preset.name),
                    "reconfigure",
                ],
            ),
        }
    }

    pub(crate) fn display_command(&self, args: &[OsString]) -> String {
        std::iter::once(self.executable().as_os_str())
            .chain(args.iter().map(OsString::as_os_str))
            .map(|a| a.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn should_pin_make_program_arg(build_dir: &Path, expected_ninja: &Path) -> bool {
    let cache_path = build_dir.join("CMakeCache.txt");
    let Ok(raw) = std::fs::read_to_string(&cache_path) else {
        return true;
    };
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(rhs) = trimmed
            .strip_prefix("CMAKE_MAKE_PROGRAM:FILEPATH=")
            .or_else(|| trimmed.strip_prefix("CMAKE_MAKE_PROGRAM:STRING="))
            .or_else(|| trimmed.strip_prefix("CMAKE_MAKE_PROGRAM="))
        {
            let cached = rhs.trim();
            if cached.is_empty() {
                return true;
            }
            let normalized = if cfg!(windows) {
                cached.replace('/', "\\")
            } else {
                cached.to_string()
            };
            return FilePathKey::from_path(Path::new(&normalized))
                != FilePathKey::from_path(expected_ninja);
        }
    }
    true
}

/// Discovered host toolchain inputs used to resolve the active Target's `ResolvedGnuToolchain`
/// AFTER `.pinara/project.toml`, `.pinara/local.toml`, and `provider` have been loaded (`P1-2`).
#[derive(Debug, Clone, Default)]
pub struct CmakeToolchainResolveContext {
    pub available_profiles: Vec<CompilerProfileSpec>,
    pub user_family_defaults: BTreeMap<CompilerFamily, String>,
    pub pack_index: Option<CmsisPackIndex>,
    pub ninja_executable: Option<PathBuf>,
    pub selected_target_hint: Option<String>,
}

/// Builds the deterministic `ResolvedGnuToolchain` for `(project_config, local_config, active_target)`.
pub fn resolve_gnu_toolchain_for_configs(
    project_config: &ProjectConfig,
    local_config: &LocalProjectConfig,
    active_target: Option<&str>,
    ctx: &CmakeToolchainResolveContext,
) -> ResolvedGnuToolchain {
    let gnu_profiles: Vec<CompilerProfileSpec> = ctx
        .available_profiles
        .iter()
        .filter(|p| p.family == CompilerFamily::ArmGnu)
        .cloned()
        .collect();
    let selection = resolve_target_toolchain_profile(
        active_target,
        project_config.build.toolchain.as_ref(),
        &project_config.build.target_toolchains,
        project_config.build.toolchain_profile.as_deref(),
        CompilerFamily::ArmGnu,
        Some(local_config),
        &ctx.user_family_defaults,
        &ctx.available_profiles,
        ctx.pack_index.as_ref(),
    );
    let missing_pin_err =
        if selection.local_requested_profile_id.is_some() && selection.resolved_profile.is_none() {
            selection.warning.clone()
        } else {
            None
        };
    let gnu_profile = selection
        .resolved_profile
        .filter(|p| p.family == CompilerFamily::ArmGnu);
    let isolation = if selection.selection_source.is_explicit_pin() || gnu_profiles.len() > 1 {
        BuildDirIsolationPolicy::AlwaysIsolate
    } else {
        BuildDirIsolationPolicy::Auto
    };
    ResolvedGnuToolchain::new(gnu_profile, ctx.ninja_executable.clone(), isolation)
        .with_missing_pinned_profile_error(missing_pin_err)
}

/// Result of strictly read-only CMake workspace inspection (never executes CMake or scripts).
#[derive(Debug, Clone)]
pub struct CmakeWorkspaceInspection {
    pub source_dir: PathBuf,
    pub project_config: ProjectConfig,
    pub project_config_existed: bool,
    pub project_config_error: Option<String>,
    pub local_config: LocalProjectConfig,
    pub local_config_existed: bool,
    pub local_config_error: Option<String>,
    pub presets: CmakePresetCatalog,
    pub selected_preset: Option<String>,
    pub effective_build_dir: Option<PathBuf>,
    pub resolved_gnu_toolchain: Option<ResolvedGnuToolchain>,
    pub cached_file_api: Option<CmakeFileApiSnapshot>,
    pub cached_file_api_error: Option<String>,
    pub detected_toolchain_files: Vec<PathBuf>,
}

/// Request parameters for a trusted CMake configure + File API read cycle.
#[derive(Debug, Clone)]
pub struct CmakeConfigureRequest {
    pub task_id: TaskId,
    pub workspace_id: WorkspaceId,
    pub workspace_epoch: WorkspaceEpoch,
    pub frontend: BuildFrontend,
    pub source_dir: PathBuf,
    pub preset: CmakeConfigurePreset,
    pub timeout: Duration,
}

/// Outcome of running CMake configure and reading the matching `client-pinara` File API reply.
#[derive(Debug, Clone)]
pub struct CmakeConfigureOutcome {
    pub process_result: ProcessResult,
    pub snapshot: Option<CmakeFileApiSnapshot>,
    pub file_api_error: Option<String>,
    pub diagnostics: DiagnosticCollection,
    pub toolchain_verification: Option<CmakeToolchainVerification>,
}

/// Performs a strictly read-only inspection of a CMake workspace:
/// 1. Loads `.pinara/project.toml` and `.pinara/local.toml` if present (never creates or overwrites);
/// 2. Parses `CMakePresets.json` / `CMakeUserPresets.json` (+ `include` & `inherits`);
/// 3. Resolves the active `configure_preset` (project config -> default selectable preset);
/// 4. Reads any existing `client-pinara` File API reply already present in that preset's effective `binaryDir`;
/// 5. Scans for candidate `*.cmake` toolchain files to suggest defaults for minimal preset generation.
///
/// Strictly NEVER spawns `cmake` or any external script.
pub async fn inspect_cmake_workspace_readonly(
    source_dir: PathBuf,
    cancel: CancelToken,
) -> Result<CmakeWorkspaceInspection, PinaraError> {
    inspect_cmake_workspace_with_toolchain(source_dir, None, None, cancel).await
}

pub async fn inspect_cmake_workspace_with_sdk(
    source_dir: PathBuf,
    sdk: Option<&EspIdf>,
    cancel: CancelToken,
) -> Result<CmakeWorkspaceInspection, PinaraError> {
    inspect_cmake_workspace_with_toolchain(source_dir, sdk, None, cancel).await
}

pub async fn inspect_cmake_workspace_with_toolchain(
    source_dir: PathBuf,
    sdk: Option<&EspIdf>,
    gnu_toolchain: Option<&ResolvedGnuToolchain>,
    cancel: CancelToken,
) -> Result<CmakeWorkspaceInspection, PinaraError> {
    inspect_cmake_workspace_internal(source_dir, sdk, gnu_toolchain, None, None, cancel).await
}

/// Inspects a CMake or ESP-IDF workspace by loading `project.toml`, `local.toml`, and `provider`
/// FIRST, then resolving the active Target's `ResolvedGnuToolchain` and expanding `CMakePresets`
/// with that exact environment (`P1-2` / `P2-6`).
pub async fn inspect_cmake_workspace_with_context(
    source_dir: PathBuf,
    sdk: Option<&EspIdf>,
    resolve_ctx: CmakeToolchainResolveContext,
    cancel: CancelToken,
) -> Result<CmakeWorkspaceInspection, PinaraError> {
    inspect_cmake_workspace_internal(source_dir, sdk, None, Some(resolve_ctx), None, cancel).await
}

async fn resolve_effective_build_dir_async(
    gnu_tc: Option<ResolvedGnuToolchain>,
    preset: CmakeConfigurePreset,
) -> Option<PathBuf> {
    let fallback = preset.binary_dir.clone();
    match gnu_tc {
        Some(tc) => tokio::task::spawn_blocking(move || tc.resolve_effective_build_dir(&preset))
            .await
            .ok()
            .flatten()
            .or(fallback),
        None => fallback,
    }
}

/// Asynchronously reloads `CMakePresets.json` / `CMakeUserPresets.json` using `gnu_toolchain`'s
/// environment map, resolves `effective_build_dir` off the UI thread, and reads any cached
/// `client-pinara` File API reply from that exact directory (`P1-2` / `P2-6`).
pub async fn resolve_presets_and_build_dir_for_toolchain(
    source_dir: PathBuf,
    selected_preset_hint: Option<String>,
    gnu_toolchain: ResolvedGnuToolchain,
) -> Result<
    (
        CmakePresetCatalog,
        Option<String>,
        Option<PathBuf>,
        Option<CmakeFileApiSnapshot>,
        Option<String>,
    ),
    PinaraError,
> {
    let clean_source = strip_windows_verbatim_prefix(&source_dir);
    let presets =
        load_cmake_presets_with_env(&clean_source, gnu_toolchain.effective_environment_map())
            .await?;
    let selected_preset =
        selected_preset_hint.or_else(|| presets.default_configure_preset().map(|p| p.name.clone()));

    let effective_build_dir = if let Some(ref pname) = selected_preset
        && let Some(preset) = presets.find_configure_preset(pname).cloned()
    {
        resolve_effective_build_dir_async(Some(gnu_toolchain), preset).await
    } else {
        None
    };

    let (cached_file_api, cached_file_api_error) = if let Some(ref pname) = selected_preset
        && let Some(ref bdir) = effective_build_dir
    {
        match read_file_api_reply(&clean_source, bdir, Some(pname.clone())).await {
            Ok(snap) => (snap, None),
            Err(err) => (None, Some(err.to_string())),
        }
    } else {
        (None, None)
    };

    Ok((
        presets,
        selected_preset,
        effective_build_dir,
        cached_file_api,
        cached_file_api_error,
    ))
}

pub(crate) async fn refresh_presets_for_managed_frontend(
    source_dir: &Path,
    frontend: &BuildFrontend,
    preset: &CmakeConfigurePreset,
    build_preset: Option<&CmakeBuildPreset>,
) -> (CmakeConfigurePreset, Option<CmakeBuildPreset>) {
    let Some(tc) = frontend.gnu_toolchain().cloned() else {
        return (preset.clone(), build_preset.cloned());
    };
    let clean_source = strip_windows_verbatim_prefix(source_dir);
    let preset_clone = preset.clone();
    let bp_clone = build_preset.cloned();
    tokio::task::spawn_blocking(move || {
        let has_on_disk_presets = clean_source.join("CMakePresets.json").is_file()
            || clean_source.join("CMakeUserPresets.json").is_file()
            || preset_clone.source_file.is_file();
        if !has_on_disk_presets {
            return (preset_clone, bp_clone);
        }
        let env_map = tc.effective_environment_map();
        let Ok(catalog) = load_cmake_presets_sync_with_env(&clean_source, Some(&env_map)) else {
            return (preset_clone, bp_clone);
        };
        let refreshed_cfg = catalog
            .find_configure_preset(&preset_clone.name)
            .cloned()
            .unwrap_or_else(|| preset_clone.clone());
        let refreshed_bp = match &bp_clone {
            Some(bp) => catalog
                .build_presets
                .iter()
                .find(|cand| cand.name == bp.name)
                .cloned()
                .or(bp_clone),
            None => catalog
                .build_presets_for_configure(&refreshed_cfg.name)
                .first()
                .copied()
                .cloned(),
        };
        (refreshed_cfg, refreshed_bp)
    })
    .await
    .unwrap_or_else(|_| (preset.clone(), build_preset.cloned()))
}

pub(crate) async fn inspect_cmake_workspace_internal(
    source_dir: PathBuf,
    sdk: Option<&EspIdf>,
    explicit_gnu_toolchain: Option<&ResolvedGnuToolchain>,
    resolve_ctx: Option<CmakeToolchainResolveContext>,
    provider_override: Option<pinara_core::BuildProviderKind>,
    cancel: CancelToken,
) -> Result<CmakeWorkspaceInspection, PinaraError> {
    if cancel.is_cancelled() {
        return Err(PinaraError::Cancelled(
            pinara_core::tr!("engine.cmake.scan_cancelled").to_string(),
        ));
    }

    let clean_source = strip_windows_verbatim_prefix(&source_dir);
    let store = ProjectConfigStore::for_workspace(&clean_source);
    let local_store = LocalProjectConfigStore::for_workspace(&clean_source);

    let (mut project_config, project_config_existed, project_config_error, detect_provider) =
        match store.load().await {
            Ok(loaded) => (
                loaded.config,
                loaded.existed_on_disk,
                None,
                !loaded.has_build_provider,
            ),
            Err(err) => {
                let fallback_name = clean_source
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "pinara-project".to_string());
                (
                    ProjectConfig::for_workspace_name(fallback_name),
                    store.config_path().is_file(),
                    Some(err.to_string()),
                    false,
                )
            }
        };

    let (local_config, local_config_existed, local_config_error) = match local_store.load().await {
        Ok(loaded) => (loaded.config, loaded.existed_on_disk, None),
        Err(err) => (
            LocalProjectConfig::default(),
            local_store.config_path().is_file(),
            Some(err.to_string()),
        ),
    };

    if cancel.is_cancelled() {
        return Err(PinaraError::Cancelled(
            pinara_core::tr!("engine.cmake.scan_cancelled").to_string(),
        ));
    }

    if let Some(kind) = provider_override
        && matches!(
            kind,
            pinara_core::BuildProviderKind::Cmake | pinara_core::BuildProviderKind::EspIdf
        )
    {
        project_config.build.set_provider_kind(kind);
    } else if detect_provider && esp_idf::detect(&clean_source).await {
        project_config.build.provider = pinara_core::project::ESP_IDF_PROVIDER.into();
    }

    let mut proj_for_res = project_config.clone();
    let mut local_for_res = local_config.clone();
    let _ = proj_for_res
        .build
        .migrate_legacy_toolchain_into(&mut local_for_res);

    // ESP-IDF workspaces NEVER isolate or rewrite build dirs via host Arm GNU profiles (`P1-2`).
    let mut active_gnu: Option<ResolvedGnuToolchain> = if project_config.build.is_esp_idf() {
        None
    } else if let Some(ref ctx) = resolve_ctx {
        let initial_target = ctx
            .selected_target_hint
            .as_deref()
            .or(proj_for_res.build.target.as_deref());
        Some(resolve_gnu_toolchain_for_configs(
            &proj_for_res,
            &local_for_res,
            initial_target,
            ctx,
        ))
    } else {
        explicit_gnu_toolchain.cloned()
    };

    let mut presets = if project_config.build.is_esp_idf() {
        esp_idf::catalog(&clean_source, sdk)
    } else if let Some(ref tc) = active_gnu {
        load_cmake_presets_with_env(&clean_source, tc.effective_environment_map()).await?
    } else {
        load_cmake_presets(&clean_source).await?
    };

    if cancel.is_cancelled() {
        return Err(PinaraError::Cancelled(
            pinara_core::tr!("engine.cmake.scan_cancelled").to_string(),
        ));
    }

    let mut selected_preset = project_config
        .build
        .configure_preset
        .clone()
        .or_else(|| presets.default_configure_preset().map(|p| p.name.clone()));

    let mut effective_build_dir = if let Some(preset_name) = selected_preset.as_deref()
        && let Some(preset) = presets.find_configure_preset(preset_name).cloned()
    {
        resolve_effective_build_dir_async(active_gnu.clone(), preset).await
    } else {
        None
    };

    let (mut cached_file_api, mut cached_file_api_error) = if let Some(preset_name) =
        selected_preset.as_deref()
        && let Some(ref build_dir) = effective_build_dir
    {
        match read_file_api_reply(&clean_source, build_dir, Some(preset_name.to_string())).await {
            Ok(snap) => (snap, None),
            Err(err) => (None, Some(err.to_string())),
        }
    } else {
        (None, None)
    };

    // If no target hint was saved in `project.toml`, check whether the cached File API default
    // target has a per-Target toolchain binding that changes `ResolvedGnuToolchain`, and re-sync once.
    if !project_config.build.is_esp_idf()
        && let Some(ref ctx) = resolve_ctx
        && ctx.selected_target_hint.is_none()
        && proj_for_res.build.target.is_none()
        && let Some(ref snap) = cached_file_api
        && let Some(inferred_target) = snap.resolve_selected_target(None).map(|t| t.name.clone())
    {
        let refined_tc = resolve_gnu_toolchain_for_configs(
            &proj_for_res,
            &local_for_res,
            Some(&inferred_target),
            ctx,
        );
        if active_gnu.as_ref() != Some(&refined_tc) {
            let (p2, sel2, bdir2, snap2, err2) = resolve_presets_and_build_dir_for_toolchain(
                clean_source.clone(),
                selected_preset.clone(),
                refined_tc.clone(),
            )
            .await?;
            active_gnu = Some(refined_tc);
            presets = p2;
            selected_preset = sel2;
            effective_build_dir = bdir2;
            cached_file_api = snap2;
            cached_file_api_error = err2;
        }
    }

    let detected_toolchain_files = if project_config.build.is_esp_idf() {
        Vec::new()
    } else {
        detect_candidate_toolchain_files(&clean_source).await
    };

    Ok(CmakeWorkspaceInspection {
        source_dir: clean_source,
        project_config,
        project_config_existed,
        project_config_error,
        local_config,
        local_config_existed,
        local_config_error,
        presets,
        selected_preset,
        effective_build_dir,
        resolved_gnu_toolchain: active_gnu,
        cached_file_api,
        cached_file_api_error,
        detected_toolchain_files,
    })
}

/// Suggests a `MinimalPresetSpec` tailored to the workspace (for user preview, never auto-written).
pub fn suggest_minimal_preset_spec(
    source_dir: &Path,
    preset_name: &str,
    build_type: &str,
    detected_toolchain_files: &[PathBuf],
) -> MinimalPresetSpec {
    let clean_source = strip_windows_verbatim_prefix(source_dir);
    let toolchain_file = detected_toolchain_files.first().map(|tc| {
        if let Ok(rel) = tc.strip_prefix(&clean_source) {
            let rel_posix = rel.to_string_lossy().replace('\\', "/");
            format!("${{sourceDir}}/{rel_posix}")
        } else {
            tc.to_string_lossy().replace('\\', "/")
        }
    });

    MinimalPresetSpec {
        preset_name: preset_name.to_string(),
        build_type: build_type.to_string(),
        generator: "Ninja".to_string(),
        binary_dir: "${sourceDir}/build/${presetName}".to_string(),
        toolchain_file,
        export_compile_commands: true,
    }
}

/// Executes a trusted CMake configure using `<cmake_executable> --preset <preset.name>`:
/// 1. Verifies `preset.binary_dir` is explicitly known;
/// 2. Writes `client-pinara/query.json` into `binary_dir` BEFORE invoking CMake;
/// 3. Runs CMake via `ProcessRunner` (argv array, Windows Job Object, cancel/timeout, NO silent PATH mutation);
/// 4. If configure exits 0, reads the matching `client-pinara` File API reply strictly verifying
///    source/build directories; if configure fails, stops immediately without returning stale targets.
pub async fn configure_preset_and_read_file_api(
    request: CmakeConfigureRequest,
    cancel: CancelToken,
    chunk_tx: Option<mpsc::Sender<ProcessOutputChunk>>,
) -> Result<CmakeConfigureOutcome, PinaraError> {
    configure_preset_and_read_file_api_with_locks(request, None, cancel, chunk_tx).await
}

/// Same as `configure_preset_and_read_file_api`, enforcing mutual exclusion on `preset.binary_dir`
/// via `lock_registry` so configure and build never collide on the same build directory.
pub async fn configure_preset_and_read_file_api_locked(
    request: CmakeConfigureRequest,
    lock_registry: &BuildDirLockRegistry,
    cancel: CancelToken,
    chunk_tx: Option<mpsc::Sender<ProcessOutputChunk>>,
) -> Result<CmakeConfigureOutcome, PinaraError> {
    configure_preset_and_read_file_api_with_locks(request, Some(lock_registry), cancel, chunk_tx)
        .await
}

async fn configure_preset_and_read_file_api_with_locks(
    mut request: CmakeConfigureRequest,
    lock_registry: Option<&BuildDirLockRegistry>,
    cancel: CancelToken,
    chunk_tx: Option<mpsc::Sender<ProcessOutputChunk>>,
) -> Result<CmakeConfigureOutcome, PinaraError> {
    if cancel.is_cancelled() {
        return Err(PinaraError::Cancelled(
            pinara_core::tr!("engine.cmake.configure_cancelled").to_string(),
        ));
    }

    if let Some(tc) = request.frontend.gnu_toolchain()
        && let Some(ref missing_err) = tc.missing_pinned_profile_error
    {
        return Err(PinaraError::InvalidState(missing_err.clone()));
    }

    let clean_source = strip_windows_verbatim_prefix(&request.source_dir);
    let (fresh_preset, _) = refresh_presets_for_managed_frontend(
        &clean_source,
        &request.frontend,
        &request.preset,
        None,
    )
    .await;
    request.preset = fresh_preset;

    let frontend_for_dir = request.frontend.clone();
    let preset_for_dir = request.preset.clone();
    let build_dir =
        tokio::task::spawn_blocking(move || frontend_for_dir.effective_build_dir(&preset_for_dir))
            .await
            .ok()
            .flatten()
            .ok_or_else(|| PinaraError::CmakePreset {
                path: request.preset.source_file.clone(),
                message: pinara_core::tr!(
                    "engine.cmake.preset_missing_binary_dir",
                    name = request.preset.name
                ),
            })?;

    if !request.preset.is_selectable() {
        return Err(PinaraError::CmakePreset {
            path: request.preset.source_file.clone(),
            message: pinara_core::tr!(
                "engine.cmake.preset_not_selectable",
                name = request.preset.name,
                hidden = request.preset.hidden,
                condition = request.preset.condition_status.badge_label()
            ),
        });
    }

    let _dir_guard = if let Some(registry) = lock_registry {
        Some(registry.try_acquire(
            &build_dir,
            request.task_id,
            pinara_core::tr!(
                "engine.cmake.configure_op_label",
                preset = request.preset.name
            ),
        )?)
    } else {
        None
    };

    let source_for_check = clean_source.clone();
    let dir_for_check = build_dir.clone();
    let name_for_check = request.preset.name.clone();
    let environment = request
        .frontend
        .gnu_toolchain()
        .map(ResolvedGnuToolchain::effective_environment_map);
    tokio::task::spawn_blocking(move || {
        build::validate_cached_preset_sync(
            &source_for_check,
            &dir_for_check,
            &name_for_check,
            environment.as_ref(),
        )
    })
    .await
    .map_err(|err| PinaraError::InvalidState(err.to_string()))??;

    // Step 1: Write client-pinara query BEFORE configure
    write_file_api_query(&build_dir).await?;

    if cancel.is_cancelled() {
        return Err(PinaraError::Cancelled(
            pinara_core::tr!("engine.cmake.configure_cancelled").to_string(),
        ));
    }

    // Step 2: Run `cmake --preset <exact_name>` without silently altering PATH
    let mut proc_req = ProcessRequest::new(
        request.task_id,
        request.frontend.executable(),
        clean_source.clone(),
    )
    .args(request.frontend.configure_args(&request.preset, &build_dir))
    .timeout(Some(request.timeout));
    request.frontend.apply_environment(&mut proc_req);
    proc_req.workspace_id = request.workspace_id;
    proc_req.workspace_epoch = request.workspace_epoch;

    let runner = ProcessRunner::new();
    let process_result = runner.run(proc_req, cancel.clone(), chunk_tx).await;
    let diagnostics = extract_and_resolve_diagnostics(
        clean_source.clone(),
        build_dir.clone(),
        Some(&process_result),
        None,
    )
    .await;

    if !process_result.is_success() {
        return Ok(CmakeConfigureOutcome {
            process_result,
            snapshot: None,
            file_api_error: None,
            diagnostics,
            toolchain_verification: None,
        });
    }

    // Step 3: Read matching client-pinara reply strictly following index-*.json
    match read_file_api_reply(&clean_source, &build_dir, Some(request.preset.name.clone())).await {
        Ok(Some(snapshot)) => {
            let toolchain_verification = request.frontend.gnu_toolchain().map(|tc| {
                snapshot.verify_gnu_toolchain_consistency(
                    tc.profile.as_ref(),
                    tc.ninja_executable.as_deref(),
                )
            });
            Ok(CmakeConfigureOutcome {
                process_result,
                snapshot: Some(snapshot),
                file_api_error: None,
                diagnostics,
                toolchain_verification,
            })
        }
        Ok(None) => Ok(CmakeConfigureOutcome {
            process_result,
            snapshot: None,
            file_api_error: Some(pinara_core::tr!(
                "engine.cmake.configure_ok_missing_reply",
                build_dir = build_dir.display()
            )),
            diagnostics,
            toolchain_verification: None,
        }),
        Err(err) => Ok(CmakeConfigureOutcome {
            process_result,
            snapshot: None,
            file_api_error: Some(err.to_string()),
            diagnostics,
            toolchain_verification: None,
        }),
    }
}

async fn detect_candidate_toolchain_files(source_dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let candidate_dirs = [
        source_dir.to_path_buf(),
        source_dir.join("cmake"),
        source_dir.join("cmake").join("toolchains"),
    ];

    for dir in candidate_dirs {
        let Ok(mut rd) = tokio::fs::read_dir(&dir).await else {
            continue;
        };
        while let Ok(Some(entry)) = rd.next_entry().await {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if name.ends_with(".cmake")
                && (name.contains("arm-none-eabi")
                    || name.contains("toolchain")
                    || name.contains("gcc-arm")
                    || name.contains("stm32"))
            {
                found.push(strip_windows_verbatim_prefix(&path));
            }
        }
    }

    found.sort_by(|a, b| {
        let a_arm = a
            .file_name()
            .is_some_and(|n| n.to_string_lossy().to_lowercase().contains("arm-none-eabi"));
        let b_arm = b
            .file_name()
            .is_some_and(|n| n.to_string_lossy().to_lowercase().contains("arm-none-eabi"));
        b_arm.cmp(&a_arm).then_with(|| a.cmp(b))
    });
    found
}

#[cfg(test)]
#[path = "../../../../fixtures/arm_build.rs"]
mod arm_build;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{ToolDiscoveryOptions, probe_toolchains};
    use pinara_core::{CmakeTargetType, ToolKind, ToolchainConsistencyStatus, UserToolsConfig};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_cmake_test_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("pinara-b01-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp b01 dir");
        dir
    }

    #[tokio::test]
    async fn real_cmake_preset_configure_and_file_api_extracts_target_artifact_and_toolchain() {
        let report = probe_toolchains(
            &UserToolsConfig::default(),
            ToolDiscoveryOptions::for_working_dir(std::env::current_dir().unwrap()),
            CancelToken::new(),
        )
        .await;
        let cmake_exe = report
            .ready_tool_path(ToolKind::Cmake)
            .expect("baseline machine must have CMake ready")
            .to_path_buf();
        let arm_gcc = report
            .ready_tool_path(ToolKind::ArmGcc)
            .expect("baseline machine must have Arm GCC ready")
            .to_path_buf();

        // Test with space + Chinese characters in workspace path (Development Plan 16.3)
        let dir = unique_cmake_test_dir("实测 工程");
        crate::cmake::arm_build::write_cmake(&dir, "pinara_minimal.elf", "cortex-m4", true);

        // Step 1: Strictly read-only inspection must not create build/ or .pinara/
        let inspect = inspect_cmake_workspace_readonly(dir.clone(), CancelToken::new())
            .await
            .expect("read-only inspection");
        assert!(inspect.presets.has_project_presets);
        assert_eq!(inspect.selected_preset.as_deref(), Some("Debug"));
        assert!(inspect.cached_file_api.is_none());
        assert!(!dir.join("build").exists());
        assert!(!dir.join(".pinara").exists());

        let debug_preset = inspect
            .presets
            .find_configure_preset("Debug")
            .expect("Debug preset")
            .clone();

        // Step 2: Trusted configure + File API read
        let outcome = configure_preset_and_read_file_api(
            CmakeConfigureRequest {
                task_id: TaskId(101),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                frontend: cmake_exe.clone().into(),
                source_dir: dir.clone(),
                preset: debug_preset.clone(),
                timeout: Duration::from_secs(60),
            },
            CancelToken::new(),
            None,
        )
        .await
        .expect("configure & file api");

        assert!(
            outcome.process_result.is_success(),
            "CMake configure failed:\nstdout:\n{}\nstderr:\n{}",
            outcome.process_result.stdout_lossy(),
            outcome.process_result.stderr_lossy()
        );
        assert!(
            outcome.file_api_error.is_none(),
            "file api error: {:?}",
            outcome.file_api_error
        );

        let snapshot = outcome.snapshot.expect("File API snapshot must be parsed");
        assert_eq!(snapshot.client_name, "client-pinara");
        assert!(snapshot.index_file.starts_with("index-"));
        assert_eq!(snapshot.generator_name, "Ninja");
        assert_eq!(snapshot.configure_preset.as_deref(), Some("Debug"));

        // Verify real target & artifact model
        let execs = snapshot.executable_targets();
        assert_eq!(execs.len(), 1);
        let target = execs[0];
        assert_eq!(target.name, "pinara_minimal.elf");
        assert_eq!(target.target_type, CmakeTargetType::Executable);
        assert_eq!(target.defined_in.as_deref(), Some("CMakeLists.txt:6"));
        assert_eq!(target.sources, vec!["main.c"]);
        let primary = target
            .primary_artifact
            .as_ref()
            .expect("primary artifact must be resolved");
        assert_eq!(primary.relative_path, "pinara_minimal.elf");
        assert!(primary.is_elf_candidate);
        assert!(primary.full_path.ends_with("pinara_minimal.elf"));
        assert!(!target.compile_groups.is_empty());
        assert!(
            target.compile_groups[0]
                .flags
                .iter()
                .any(|f| f.contains("-mcpu=cortex-m4"))
        );

        // Verify toolchain consistency matches R-02 detected Arm GCC
        let consistency = snapshot.check_arm_gcc_consistency(Some(&arm_gcc));
        assert!(
            matches!(consistency, ToolchainConsistencyStatus::Matched { .. }),
            "expected Matched toolchain consistency, got: {consistency:?}"
        );

        // Verify compile_commands.json was generated and inspected cleanly
        assert!(snapshot.compile_commands.exists);
        assert_eq!(snapshot.compile_commands.entry_count, 1);
        assert!(snapshot.compile_commands.conflicting_files.is_empty());

        // Step 3: Subsequent read-only inspection picks up cached File API reply without running CMake
        let inspect_after = inspect_cmake_workspace_readonly(dir.clone(), CancelToken::new())
            .await
            .expect("read-only inspection after configure");
        assert!(inspect_after.cached_file_api.is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn configure_failure_stops_immediately_and_does_not_fabricate_targets() {
        let report = probe_toolchains(
            &UserToolsConfig::default(),
            ToolDiscoveryOptions::for_working_dir(std::env::current_dir().unwrap()),
            CancelToken::new(),
        )
        .await;
        let cmake_exe = report
            .ready_tool_path(ToolKind::Cmake)
            .expect("baseline machine must have CMake ready")
            .to_path_buf();

        let dir = unique_cmake_test_dir("bad-cmake");
        crate::cmake::arm_build::write_cmake(&dir, "pinara_minimal.elf", "cortex-m4", true);
        std::fs::write(
            dir.join("CMakeLists.txt"),
            "cmake_minimum_required(VERSION 3.22)\nproject(broken C)\nmessage(FATAL_ERROR \"intentional B-01 configure failure\")\n",
        )
        .unwrap();

        let inspect = inspect_cmake_workspace_readonly(dir.clone(), CancelToken::new())
            .await
            .expect("inspect broken cmake project");
        let debug_preset = inspect
            .presets
            .find_configure_preset("Debug")
            .expect("Debug preset")
            .clone();

        let outcome = configure_preset_and_read_file_api(
            CmakeConfigureRequest {
                task_id: TaskId(102),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                frontend: cmake_exe.into(),
                source_dir: dir.clone(),
                preset: debug_preset,
                timeout: Duration::from_secs(30),
            },
            CancelToken::new(),
            None,
        )
        .await
        .expect("configure outcome");

        assert!(!outcome.process_result.is_success());
        assert!(outcome.snapshot.is_none());
        assert!(
            outcome
                .process_result
                .stderr_lossy()
                .contains("intentional B-01 configure failure")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn deterministic_gnu_injection_overrides_hostile_path_verifies_make_program_and_isolates_profiles()
     {
        use pinara_core::{BuildActionKind, BuildStatus};

        let report = probe_toolchains(
            &UserToolsConfig::default(),
            ToolDiscoveryOptions::for_working_dir(std::env::current_dir().unwrap()),
            CancelToken::new(),
        )
        .await;
        let cmake_exe = report
            .ready_tool_path(ToolKind::Cmake)
            .expect("baseline machine must have CMake ready")
            .to_path_buf();
        let system_ninja = report
            .ready_tool_path(ToolKind::Ninja)
            .expect("baseline machine must have Ninja ready")
            .to_path_buf();
        let real_gnu_profile = report
            .compiler_profiles
            .iter()
            .find(|p| p.family == pinara_core::CompilerFamily::ArmGnu)
            .expect("baseline machine must have an ArmGnu compiler profile")
            .clone();

        // Workspace & custom tool dirs deliberately include Chinese characters + spaces.
        let root = unique_cmake_test_dir("双套件 隔离 核验");
        let ws_dir = root.join("固件 工程");
        std::fs::create_dir_all(&ws_dir).unwrap();
        crate::cmake::arm_build::write_cmake(&ws_dir, "pinara_minimal.elf", "cortex-m4", true);

        // 1. Copy `ninja.exe` into an isolated Chinese+space path so we verify `CMAKE_MAKE_PROGRAM`
        // points to our locked Ninja rather than any host PATH Ninja.
        let isolated_ninja_dir = root.join("锁定 Ninja 目录");
        std::fs::create_dir_all(&isolated_ninja_dir).unwrap();
        let locked_ninja = isolated_ninja_dir.join("ninja.exe");
        std::fs::copy(&system_ninja, &locked_ninja).expect("copy ninja.exe to isolated dir");

        // 2. Create a hostile/decoy `arm-none-eabi-gcc.exe` directory placed FIRST in base `PATH`
        // (while stripping the real Arm GCC & Ninja directories from base `PATH`).
        let decoy_gcc_dir = root.join("干扰 GCC").join("bin");
        std::fs::create_dir_all(&decoy_gcc_dir).unwrap();
        let sys_root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let win32_dir = sys_root.join("System32");
        let benign_non_compiler = win32_dir.join("hostname.exe");
        if benign_non_compiler.is_file() {
            std::fs::copy(
                &benign_non_compiler,
                decoy_gcc_dir.join("arm-none-eabi-gcc.exe"),
            )
            .expect("create decoy arm-none-eabi-gcc.exe");
        }

        // Build hostile base environment: only decoy GCC dir + Windows System32 on PATH!
        let mut hostile_env: BTreeMap<String, String> = std::env::vars()
            .filter(|(k, _)| {
                !k.eq_ignore_ascii_case("PATH") && !k.eq_ignore_ascii_case("CMAKE_MAKE_PROGRAM")
            })
            .collect();
        let hostile_path = std::env::join_paths([&decoy_gcc_dir, &win32_dir])
            .unwrap()
            .to_string_lossy()
            .into_owned();
        hostile_env.insert("Path".to_string(), hostile_path);

        // Also reference `$env{PINARA_TOOLCHAIN_PROFILE}` in a user preset to verify `presets.rs`
        // and child CMake share the exact same injected environment dictionary (`G-02` / `T2-03`).
        let user_presets = serde_json::json!({
            "version": 6,
            "configurePresets": [
                {
                    "name": "EnvCheckedDebug",
                    "inherits": "Debug",
                    "cacheVariables": {
                        "PINARA_OBSERVED_PROFILE": "$env{PINARA_TOOLCHAIN_PROFILE}"
                    }
                }
            ]
        });
        std::fs::write(
            ws_dir.join("CMakeUserPresets.json"),
            serde_json::to_string_pretty(&user_presets).unwrap(),
        )
        .unwrap();

        // Profile A (`AlwaysIsolate`) -> `build/Debug-<profile_a>`
        let tc_a = ResolvedGnuToolchain::new(
            Some(real_gnu_profile.clone()),
            Some(locked_ninja.clone()),
            BuildDirIsolationPolicy::AlwaysIsolate,
        )
        .with_base_env(hostile_env.clone());

        let inspect_a = inspect_cmake_workspace_with_toolchain(
            ws_dir.clone(),
            None,
            Some(&tc_a),
            CancelToken::new(),
        )
        .await
        .expect("inspect with tc_a");

        let env_preset = inspect_a
            .presets
            .find_configure_preset("EnvCheckedDebug")
            .expect("EnvCheckedDebug preset");
        assert_eq!(
            env_preset
                .cache_variables
                .get("PINARA_OBSERVED_PROFILE")
                .and_then(|v| v.value.as_deref()),
            Some(real_gnu_profile.profile_id.as_str())
        );

        let debug_preset = inspect_a
            .presets
            .find_configure_preset("Debug")
            .expect("Debug preset")
            .clone();
        let debug_build_preset = inspect_a
            .presets
            .build_presets_for_configure("Debug")
            .first()
            .copied()
            .cloned();

        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let (log_tx, _log_rx) = mpsc::channel(64);
        let mut build_req_a = CmakeBuildRequest::new(
            TaskId(301),
            WorkspaceId(1),
            WorkspaceEpoch(1),
            BuildActionKind::Build,
            BuildFrontend::cmake_with_toolchain(cmake_exe.clone(), tc_a),
            ws_dir.clone(),
            debug_preset.clone(),
        );
        build_req_a.build_preset = debug_build_preset.clone();

        let locks = BuildDirLockRegistry::new();
        let outcome_a = run_cmake_build_pipeline(
            build_req_a,
            locks.clone(),
            CancelToken::new(),
            event_tx,
            log_tx,
        )
        .await;

        assert_eq!(
            outcome_a.summary.status,
            BuildStatus::Succeeded,
            "Build with Profile A failed under hostile PATH:\nconfigure={:?}\nbuild={:?}",
            outcome_a
                .configure_result
                .as_ref()
                .map(|r| r.stderr_lossy()),
            outcome_a.build_result.as_ref().map(|r| r.stderr_lossy()),
        );
        let verif_a = outcome_a
            .toolchain_verification
            .as_ref()
            .expect("must produce post-configure File API verification");
        assert!(
            verif_a.is_fully_consistent(),
            "File API verification discrepancies: {:?}",
            verif_a.discrepancy_messages()
        );
        assert_eq!(verif_a.make_program_matched, Some(true));
        assert!(outcome_a.summary.verified_elf.is_some());

        // 3. Switch to Profile B (`arm-gnu-alt`) on the same workspace: must isolate into
        // `build/Debug-arm-gnu-alt` without colliding with Profile A's `CMakeCache.txt`!
        let mut profile_b = real_gnu_profile.clone();
        profile_b.profile_id = "arm-gnu-alt".to_string();
        let tc_b = ResolvedGnuToolchain::new(
            Some(profile_b),
            Some(locked_ninja.clone()),
            BuildDirIsolationPolicy::AlwaysIsolate,
        )
        .with_base_env(hostile_env);

        let (event_tx_b, _event_rx_b) = mpsc::unbounded_channel();
        let (log_tx_b, _log_rx_b) = mpsc::channel(64);
        let mut build_req_b = CmakeBuildRequest::new(
            TaskId(302),
            WorkspaceId(1),
            WorkspaceEpoch(1),
            BuildActionKind::Build,
            BuildFrontend::cmake_with_toolchain(cmake_exe, tc_b),
            ws_dir.clone(),
            debug_preset,
        );
        build_req_b.build_preset = debug_build_preset;

        let outcome_b =
            run_cmake_build_pipeline(build_req_b, locks, CancelToken::new(), event_tx_b, log_tx_b)
                .await;

        assert_eq!(outcome_b.summary.status, BuildStatus::Succeeded);
        assert_ne!(
            FilePathKey::from_path(&outcome_a.summary.build_dir),
            FilePathKey::from_path(&outcome_b.summary.build_dir),
            "switching compiler profiles must isolate build directories"
        );
        assert!(outcome_a.summary.build_dir.join("CMakeCache.txt").is_file());
        assert!(outcome_b.summary.build_dir.join("CMakeCache.txt").is_file());

        let _ = std::fs::remove_dir_all(&root);
    }

    fn build_forwarding_gnu_suite_clone(
        real_profile: &CompilerProfileSpec,
        dest_suite_root: &Path,
    ) -> CompilerProfileSpec {
        let bin_dir = dest_suite_root.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let real_bin = real_profile.bin_dir().expect("real gnu bin dir");
        let escaped_real_bin = real_bin.to_string_lossy().replace('\\', "\\\\");
        let wrapper_rs = dest_suite_root.join("forwarder.rs");
        let wrapper_src = format!(
            r#"use std::path::Path;
use std::process::{{Command, exit}};
fn main() {{
    let exe = std::env::current_exe().expect("current_exe");
    let leaf = exe.file_name().expect("file_name");
    let target = Path::new("{escaped_real_bin}").join(leaf);
    let status = Command::new(target)
        .args(std::env::args_os().skip(1))
        .status()
        .expect("spawn target tool");
    exit(status.code().unwrap_or(1));
}}
"#
        );
        std::fs::write(&wrapper_rs, wrapper_src).unwrap();
        let proto_exe = bin_dir.join("arm-none-eabi-gcc.exe");
        let rustc_status = std::process::Command::new("rustc")
            .args([
                "--edition=2021",
                wrapper_rs.to_str().unwrap(),
                "-o",
                proto_exe.to_str().unwrap(),
            ])
            .status()
            .expect("compile forwarding compiler wrapper with rustc");
        assert!(rustc_status.success(), "rustc wrapper compile must succeed");

        for tool_name in [
            "arm-none-eabi-g++.exe",
            "arm-none-eabi-as.exe",
            "arm-none-eabi-ld.exe",
            "arm-none-eabi-ar.exe",
            "arm-none-eabi-ranlib.exe",
            "arm-none-eabi-objcopy.exe",
        ] {
            std::fs::copy(&proto_exe, bin_dir.join(tool_name)).unwrap();
        }

        let clean_c =
            strip_windows_verbatim_prefix(&std::fs::canonicalize(&proto_exe).unwrap_or(proto_exe));
        let clean_cxx = strip_windows_verbatim_prefix(
            &std::fs::canonicalize(bin_dir.join("arm-none-eabi-g++.exe"))
                .unwrap_or_else(|_| bin_dir.join("arm-none-eabi-g++.exe")),
        );
        let clean_as = strip_windows_verbatim_prefix(
            &std::fs::canonicalize(bin_dir.join("arm-none-eabi-as.exe"))
                .unwrap_or_else(|_| bin_dir.join("arm-none-eabi-as.exe")),
        );
        let clean_ld = strip_windows_verbatim_prefix(
            &std::fs::canonicalize(bin_dir.join("arm-none-eabi-ld.exe"))
                .unwrap_or_else(|_| bin_dir.join("arm-none-eabi-ld.exe")),
        );
        let clean_objcopy = strip_windows_verbatim_prefix(
            &std::fs::canonicalize(bin_dir.join("arm-none-eabi-objcopy.exe"))
                .unwrap_or_else(|_| bin_dir.join("arm-none-eabi-objcopy.exe")),
        );
        let clean_root = strip_windows_verbatim_prefix(
            &std::fs::canonicalize(dest_suite_root)
                .unwrap_or_else(|_| dest_suite_root.to_path_buf()),
        );

        CompilerProfileSpec {
            profile_id: CompilerFamily::ArmGnu
                .build_local_profile_id(&real_profile.detected_version, &clean_c),
            family: CompilerFamily::ArmGnu,
            root_dir: clean_root,
            compiler_c: clean_c,
            compiler_cxx: Some(clean_cxx),
            assembler: clean_as,
            linker: clean_ld,
            objcopy_or_fromelf: Some(clean_objcopy),
            detected_version: real_profile.detected_version.clone(),
            raw_version_line: real_profile.raw_version_line.clone(),
            system_include_dirs: Vec::new(),
            source: pinara_core::ToolPathSource::ExtraSearchDir,
        }
    }

    #[tokio::test]
    async fn esp_idf_auto_detected_workspace_ignores_dual_gnu_toolchains_and_reads_sdk_build_dir() {
        let root = unique_cmake_test_dir("p12-esp-idf");
        std::fs::write(
            root.join("CMakeLists.txt"),
            "include(\"$ENV{IDF_PATH}/tools/cmake/project.cmake\")\n",
        )
        .unwrap();

        let sdk_build_dir = root.join("build");
        let reply_dir = sdk_build_dir
            .join(".cmake")
            .join("api")
            .join("v1")
            .join("reply");
        std::fs::create_dir_all(&reply_dir).unwrap();
        let clean_src_posix = strip_windows_verbatim_prefix(&root)
            .to_string_lossy()
            .replace('\\', "/");
        let clean_bld_posix = strip_windows_verbatim_prefix(&sdk_build_dir)
            .to_string_lossy()
            .replace('\\', "/");
        std::fs::write(
            reply_dir.join("target-esp_app-Debug-1.json"),
            r#"{
                "name": "esp_app.elf",
                "id": "esp_app.elf::@1",
                "type": "EXECUTABLE",
                "artifacts": [{ "path": "esp_app.elf" }],
                "sources": [{ "path": "main/main.c" }]
            }"#,
        )
        .unwrap();
        std::fs::write(
            reply_dir.join("codemodel-v2-1.json"),
            serde_json::json!({
                "paths": { "source": clean_src_posix, "build": clean_bld_posix },
                "configurations": [{
                    "name": "Debug",
                    "targets": [{
                        "name": "esp_app.elf",
                        "id": "esp_app.elf::@1",
                        "jsonFile": "target-esp_app-Debug-1.json"
                    }]
                }]
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            reply_dir.join("index-2026-12-12T00-00-00-0001.json"),
            r#"{
                "cmake": {
                    "version": { "string": "4.4.2" },
                    "paths": { "cmake": "C:/CMake/bin/cmake.exe" },
                    "generator": { "name": "Ninja", "multiConfig": false }
                },
                "reply": {
                    "client-pinara": {
                        "query.json": {
                            "responses": [
                                { "kind": "codemodel", "version": { "major": 2, "minor": 7 }, "jsonFile": "codemodel-v2-1.json" }
                            ]
                        }
                    }
                }
            }"#,
        )
        .unwrap();

        let fake_gnu_1 = CompilerProfileSpec {
            profile_id: "arm-gnu-13.3.1-aaaa1111".into(),
            family: CompilerFamily::ArmGnu,
            root_dir: PathBuf::from(r"C:\gnu1"),
            compiler_c: PathBuf::from(r"C:\gnu1\bin\arm-none-eabi-gcc.exe"),
            compiler_cxx: None,
            assembler: PathBuf::from(r"C:\gnu1\bin\arm-none-eabi-gcc.exe"),
            linker: PathBuf::from(r"C:\gnu1\bin\arm-none-eabi-gcc.exe"),
            objcopy_or_fromelf: None,
            detected_version: "13.3.1".into(),
            raw_version_line: String::new(),
            system_include_dirs: Vec::new(),
            source: pinara_core::ToolPathSource::PathEnv,
        };
        let mut fake_gnu_2 = fake_gnu_1.clone();
        fake_gnu_2.profile_id = "arm-gnu-14.2.1-bbbb2222".into();
        fake_gnu_2.compiler_c = PathBuf::from(r"C:\gnu2\bin\arm-none-eabi-gcc.exe");

        let ctx = CmakeToolchainResolveContext {
            available_profiles: vec![fake_gnu_1, fake_gnu_2],
            ..Default::default()
        };
        let inspected =
            inspect_cmake_workspace_with_context(root.clone(), None, ctx, CancelToken::new())
                .await
                .expect("inspect esp_idf_minimal_c");

        assert!(inspected.project_config.build.is_esp_idf());
        assert!(inspected.resolved_gnu_toolchain.is_none());
        assert_eq!(
            inspected
                .effective_build_dir
                .as_deref()
                .map(FilePathKey::from_path),
            Some(FilePathKey::from_path(&sdk_build_dir)),
            "ESP-IDF workspace must read SDK original build directory even with 2 GNU toolchains"
        );
        let snap = inspected
            .cached_file_api
            .expect("must read cached File API reply from SDK build/ dir");
        assert_eq!(snap.executable_targets()[0].name, "esp_app.elf");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn locked_gcc_enforced_over_preset_path_and_unsatisfiable_lock_blocks_build_and_cached_reuse()
     {
        use pinara_core::{BuildActionKind, BuildFailureKind, BuildStatus};

        let report = probe_toolchains(
            &UserToolsConfig::default(),
            ToolDiscoveryOptions::isolated(),
            CancelToken::new(),
        )
        .await;
        let cmake_exe = report
            .ready_tool_path(ToolKind::Cmake)
            .expect("CMake ready")
            .to_path_buf();
        let system_ninja = report
            .ready_tool_path(ToolKind::Ninja)
            .expect("Ninja ready")
            .to_path_buf();
        let real_gnu = report
            .compiler_profiles
            .iter()
            .find(|p| p.family == CompilerFamily::ArmGnu)
            .expect("ArmGnu profile ready")
            .clone();

        let root = unique_cmake_test_dir("P13 中文 空格 双套件");
        let gcc_a = build_forwarding_gnu_suite_clone(&real_gnu, &root.join("套件 A 目录"));
        let gcc_b = build_forwarding_gnu_suite_clone(&real_gnu, &root.join("套件 B 目录"));
        let ninja_dir = root.join("锁定 Ninja 目录");
        std::fs::create_dir_all(&ninja_dir).unwrap();
        let locked_ninja = ninja_dir.join("ninja.exe");
        std::fs::copy(&system_ninja, &locked_ninja).unwrap();

        let ws_dir = root.join("测试 固件 工程");
        std::fs::create_dir_all(&ws_dir).unwrap();
        crate::cmake::arm_build::write_cmake(&ws_dir, "pinara_minimal.elf", "cortex-m4", true);

        std::fs::write(
            ws_dir.join("cpp_part.cpp"),
            "extern \"C\" int pinara_cxx_add(int a, int b) { return a + b; }\n",
        )
        .unwrap();
        // Preprocess .S so MinGW as reads a temporary file instead of a non-ANSI source path.
        std::fs::write(
            ws_dir.join("asm_part.S"),
            ".syntax unified\n.thumb\n.global pinara_asm_nop\n.type pinara_asm_nop, %function\npinara_asm_nop:\n  bx lr\n",
        )
        .unwrap();
        std::fs::write(
            ws_dir.join("CMakeLists.txt"),
            r#"cmake_minimum_required(VERSION 3.22)
project(pinara_p13 LANGUAGES C CXX ASM)
add_executable(pinara_minimal.elf main.c cpp_part.cpp asm_part.S)
target_compile_options(pinara_minimal.elf PRIVATE -mcpu=cortex-m4 -mthumb -ffreestanding -O0 -g)
file(RELATIVE_PATH linker_script "${CMAKE_CURRENT_BINARY_DIR}" "${CMAKE_CURRENT_SOURCE_DIR}/stm32f4_min.ld")
target_link_options(pinara_minimal.elf PRIVATE -mcpu=cortex-m4 -mthumb -nostdlib -Wl,-T,${linker_script} -Wl,--gc-sections)
"#,
        )
        .unwrap();
        std::fs::write(
            ws_dir.join("arm-none-eabi.cmake"),
            r#"set(CMAKE_SYSTEM_NAME Generic)
set(CMAKE_SYSTEM_PROCESSOR arm)
set(CMAKE_C_COMPILER arm-none-eabi-gcc)
set(CMAKE_CXX_COMPILER arm-none-eabi-g++)
set(CMAKE_ASM_COMPILER arm-none-eabi-gcc)
set(CMAKE_TRY_COMPILE_TARGET_TYPE STATIC_LIBRARY)
"#,
        )
        .unwrap();

        let gcc_b_bin_str = gcc_b.bin_dir().unwrap().to_string_lossy().into_owned();
        let gcc_b_cc_posix = gcc_b.compiler_c.to_string_lossy().replace('\\', "/");
        let presets_json = serde_json::json!({
            "version": 6,
            "configurePresets": [{
                "name": "Debug",
                "generator": "Ninja",
                "binaryDir": "${sourceDir}/build/Debug",
                "toolchainFile": "${sourceDir}/arm-none-eabi.cmake",
                "environment": {
                    "PATH": format!("{gcc_b_bin_str};$penv{{PATH}}")
                },
                "cacheVariables": {
                    "CMAKE_BUILD_TYPE": "Debug",
                    "CMAKE_EXPORT_COMPILE_COMMANDS": "ON",
                    "CMAKE_C_COMPILER": gcc_b_cc_posix
                }
            }]
        });
        std::fs::write(
            ws_dir.join("CMakePresets.json"),
            serde_json::to_string_pretty(&presets_json).unwrap(),
        )
        .unwrap();

        // Subcase 1: Locked `GCC A` overrides Preset `PATH` & `cacheVariables`; File API reports C/CXX/ASM + Ninja!
        let tc_lock_a = ResolvedGnuToolchain::new(
            Some(gcc_a.clone()),
            Some(locked_ninja.clone()),
            BuildDirIsolationPolicy::AlwaysIsolate,
        );
        let inspect = inspect_cmake_workspace_with_toolchain(
            ws_dir.clone(),
            None,
            Some(&tc_lock_a),
            CancelToken::new(),
        )
        .await
        .unwrap();
        let debug_preset = inspect
            .presets
            .find_configure_preset("Debug")
            .unwrap()
            .clone();

        let locks = BuildDirLockRegistry::new();
        let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
        let (lg_tx, _lg_rx) = mpsc::channel(64);
        let outcome_enforced = run_cmake_build_pipeline(
            CmakeBuildRequest::new(
                TaskId(701),
                WorkspaceId(1),
                WorkspaceEpoch(1),
                BuildActionKind::Build,
                BuildFrontend::cmake_with_toolchain(cmake_exe.clone(), tc_lock_a),
                ws_dir.clone(),
                debug_preset.clone(),
            ),
            locks.clone(),
            CancelToken::new(),
            ev_tx,
            lg_tx,
        )
        .await;

        assert_eq!(
            outcome_enforced.summary.status,
            BuildStatus::Succeeded,
            "enforced GCC A build failed: cfg={:?} bld_out={:?} bld_err={:?}",
            outcome_enforced
                .configure_result
                .as_ref()
                .map(|r| r.stderr_lossy()),
            outcome_enforced
                .build_result
                .as_ref()
                .map(|r| r.stdout_lossy()),
            outcome_enforced
                .build_result
                .as_ref()
                .map(|r| r.stderr_lossy())
        );
        let verif = outcome_enforced
            .toolchain_verification
            .as_ref()
            .expect("verification present");
        assert!(
            verif.is_fully_consistent(),
            "discrepancies: {:?}",
            verif.discrepancy_messages()
        );
        assert!(matches!(
            &verif.c_status,
            ToolchainConsistencyStatus::Matched { compiler_path, .. }
                if FilePathKey::from_path(compiler_path) == FilePathKey::from_path(&gcc_a.compiler_c)
        ));
        assert!(matches!(
            verif.cxx_status.as_ref(),
            Some(ToolchainConsistencyStatus::Matched { compiler_path, .. })
                if FilePathKey::from_path(compiler_path) == FilePathKey::from_path(gcc_a.compiler_cxx.as_ref().unwrap())
        ));
        assert!(matches!(
            verif.asm_status.as_ref(),
            Some(ToolchainConsistencyStatus::Matched { .. })
        ));
        assert_eq!(verif.make_program_matched, Some(true));
        assert!(outcome_enforced.summary.verified_elf.is_some());

        // Subcase 2: Unsatisfiable lock (`toolchainFile` FORCE-sets `GCC B`'s absolute path).
        let gcc_b_cxx_posix = gcc_b
            .compiler_cxx
            .as_ref()
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        std::fs::write(
            ws_dir.join("arm-none-eabi.cmake"),
            format!(
                "set(CMAKE_SYSTEM_NAME Generic)\nset(CMAKE_SYSTEM_PROCESSOR arm)\nset(CMAKE_C_COMPILER \"{gcc_b_cc_posix}\" CACHE FILEPATH \"\" FORCE)\nset(CMAKE_CXX_COMPILER \"{gcc_b_cxx_posix}\" CACHE FILEPATH \"\" FORCE)\nset(CMAKE_ASM_COMPILER \"{gcc_b_cc_posix}\" CACHE FILEPATH \"\" FORCE)\nset(CMAKE_TRY_COMPILE_TARGET_TYPE STATIC_LIBRARY)\n"
            ),
        )
        .unwrap();

        let mut forced_profile_a = gcc_a.clone();
        forced_profile_a.profile_id = format!("{}-forcedcheck", gcc_a.profile_id);
        let tc_unsatisfied_a = ResolvedGnuToolchain::new(
            Some(forced_profile_a),
            Some(locked_ninja.clone()),
            BuildDirIsolationPolicy::AlwaysIsolate,
        );
        let (ev_tx2, _ev_rx2) = mpsc::unbounded_channel();
        let (lg_tx2, _lg_rx2) = mpsc::channel(64);
        let outcome_blocked_fresh = run_cmake_build_pipeline(
            CmakeBuildRequest::new(
                TaskId(702),
                WorkspaceId(1),
                WorkspaceEpoch(1),
                BuildActionKind::Build,
                BuildFrontend::cmake_with_toolchain(cmake_exe.clone(), tc_unsatisfied_a),
                ws_dir.clone(),
                debug_preset.clone(),
            ),
            locks.clone(),
            CancelToken::new(),
            ev_tx2,
            lg_tx2,
        )
        .await;

        assert!(
            matches!(
                outcome_blocked_fresh.summary.status,
                BuildStatus::Failed {
                    kind: BuildFailureKind::ConfigureFailed,
                    ..
                }
            ),
            "expected ConfigureFailed before build, got {:?}",
            outcome_blocked_fresh.summary.status
        );
        assert!(
            outcome_blocked_fresh.build_result.is_none(),
            "cmake --build must NEVER execute after File API compiler mismatch"
        );
        assert!(outcome_blocked_fresh.summary.verified_elf.is_none());
        assert!(outcome_blocked_fresh.summary.artifact.is_none());
        assert!(
            !outcome_blocked_fresh
                .summary
                .build_dir
                .join("pinara_minimal.elf")
                .exists(),
            "wrong-suite ELF artifact must never be produced"
        );

        // Subcase 3: Reusing an already-configured cache (`ConfigureOnly` with GCC B into base `build/Debug`,
        // then `Build` with `PreserveBase` + locked `GCC A`) MUST also block before `cmake --build`!
        let tc_b_base = ResolvedGnuToolchain::new(
            Some(gcc_b),
            Some(locked_ninja.clone()),
            BuildDirIsolationPolicy::PreserveBase,
        );
        let (ev_tx3, _ev_rx3) = mpsc::unbounded_channel();
        let (lg_tx3, _lg_rx3) = mpsc::channel(64);
        let cfg_b = run_cmake_build_pipeline(
            CmakeBuildRequest::new(
                TaskId(703),
                WorkspaceId(1),
                WorkspaceEpoch(1),
                BuildActionKind::ConfigureOnly,
                BuildFrontend::cmake_with_toolchain(cmake_exe.clone(), tc_b_base),
                ws_dir.clone(),
                debug_preset.clone(),
            ),
            locks.clone(),
            CancelToken::new(),
            ev_tx3,
            lg_tx3,
        )
        .await;
        assert_eq!(cfg_b.summary.status, BuildStatus::Succeeded);
        assert!(!cfg_b.summary.build_dir.join("pinara_minimal.elf").exists());

        let tc_a_reuse_base = ResolvedGnuToolchain::new(
            Some(gcc_a),
            Some(locked_ninja),
            BuildDirIsolationPolicy::PreserveBase,
        );
        let (ev_tx4, _ev_rx4) = mpsc::unbounded_channel();
        let (lg_tx4, _lg_rx4) = mpsc::channel(64);
        let outcome_blocked_cached = run_cmake_build_pipeline(
            CmakeBuildRequest::new(
                TaskId(704),
                WorkspaceId(1),
                WorkspaceEpoch(1),
                BuildActionKind::Build,
                BuildFrontend::cmake_with_toolchain(cmake_exe, tc_a_reuse_base),
                ws_dir.clone(),
                debug_preset,
            ),
            locks,
            CancelToken::new(),
            ev_tx4,
            lg_tx4,
        )
        .await;

        assert!(
            matches!(
                outcome_blocked_cached.summary.status,
                BuildStatus::Failed { .. }
            ),
            "reusing incompatible cached build dir must fail before build, got {:?}",
            outcome_blocked_cached.summary.status
        );
        assert!(outcome_blocked_cached.build_result.is_none());
        assert!(outcome_blocked_cached.summary.verified_elf.is_none());
        assert!(
            !outcome_blocked_cached
                .summary
                .build_dir
                .join("pinara_minimal.elf")
                .exists()
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn isolated_build_dir_preserves_build_preset_inherited_env_native_options_and_external_project_toolchain()
     {
        use pinara_core::{BuildActionKind, BuildStatus};

        let report = probe_toolchains(
            &UserToolsConfig::default(),
            ToolDiscoveryOptions::isolated(),
            CancelToken::new(),
        )
        .await;
        let cmake_exe = report
            .ready_tool_path(ToolKind::Cmake)
            .expect("CMake ready")
            .to_path_buf();
        let system_ninja = report
            .ready_tool_path(ToolKind::Ninja)
            .expect("Ninja ready")
            .to_path_buf();
        let real_gnu = report
            .compiler_profiles
            .iter()
            .find(|p| p.family == CompilerFamily::ArmGnu)
            .expect("ArmGnu ready")
            .clone();

        let root = unique_cmake_test_dir("P22 隔离 子构建");
        let gcc_a = build_forwarding_gnu_suite_clone(&real_gnu, &root.join("套件A"));
        let gcc_b = build_forwarding_gnu_suite_clone(&real_gnu, &root.join("套件B"));
        let ws_dir = root.join("主工程");
        let sub_dir = ws_dir.join("ext_sub");
        std::fs::create_dir_all(&sub_dir).unwrap();
        crate::cmake::arm_build::write_cmake(&ws_dir, "pinara_minimal.elf", "cortex-m4", true);

        std::fs::write(sub_dir.join("sub.c"), "int sub_magic(void) { return 7; }\n").unwrap();
        std::fs::write(
            sub_dir.join("CMakeLists.txt"),
            r#"cmake_minimum_required(VERSION 3.22)
set(CMAKE_SYSTEM_NAME Generic)
set(CMAKE_SYSTEM_PROCESSOR arm)
set(CMAKE_TRY_COMPILE_TARGET_TYPE STATIC_LIBRARY)
project(ext_sub LANGUAGES C)
if(NOT "$ENV{PINARA_CFG_INHERITED}" STREQUAL "cfg_token_42")
    message(FATAL_ERROR "missing inherited configurePreset env: '$ENV{PINARA_CFG_INHERITED}'")
endif()
if(NOT "$ENV{PINARA_BUILD_OWN}" STREQUAL "cfg_token_42_and_build")
    message(FATAL_ERROR "missing buildPreset env: '$ENV{PINARA_BUILD_OWN}'")
endif()
file(WRITE "${REPORT_OUT}" "CC=${CMAKE_C_COMPILER}\nCFG=$ENV{PINARA_CFG_INHERITED}\nBLD=$ENV{PINARA_BUILD_OWN}\n")
add_library(sublib STATIC sub.c)
"#,
        )
        .unwrap();

        std::fs::write(
            ws_dir.join("CMakeLists.txt"),
            r#"cmake_minimum_required(VERSION 3.22)
project(pinara_p22 LANGUAGES C)
include(ExternalProject)
ExternalProject_Add(ext_sub_proj
    SOURCE_DIR "${CMAKE_SOURCE_DIR}/ext_sub"
    BINARY_DIR "${CMAKE_BINARY_DIR}/ext_sub_build"
    CMAKE_ARGS
        "-DREPORT_OUT=${CMAKE_BINARY_DIR}/subbuild_report.txt"
    INSTALL_COMMAND ""
)
add_executable(pinara_minimal.elf main.c)
add_dependencies(pinara_minimal.elf ext_sub_proj)
target_compile_options(pinara_minimal.elf PRIVATE -mcpu=cortex-m4 -mthumb -ffreestanding -O0 -g)
file(RELATIVE_PATH linker_script "${CMAKE_CURRENT_BINARY_DIR}" "${CMAKE_CURRENT_SOURCE_DIR}/stm32f4_min.ld")
target_link_options(pinara_minimal.elf PRIVATE -mcpu=cortex-m4 -mthumb -nostdlib -Wl,-T,${linker_script} -Wl,--gc-sections)
"#,
        )
        .unwrap();

        let presets_json = serde_json::json!({
            "version": 6,
            "configurePresets": [{
                "name": "Debug",
                "generator": "Ninja",
                "binaryDir": "${sourceDir}/build/Debug",
                "toolchainFile": "${sourceDir}/arm-none-eabi.cmake",
                "environment": {
                    "PINARA_CFG_INHERITED": "cfg_token_42"
                }
            }],
            "buildPresets": [{
                "name": "DebugBuild",
                "configurePreset": "Debug",
                "environment": {
                    "PINARA_BUILD_OWN": "$env{PINARA_CFG_INHERITED}_and_build"
                },
                "nativeToolOptions": ["-v"]
            }]
        });
        std::fs::write(
            ws_dir.join("CMakePresets.json"),
            serde_json::to_string_pretty(&presets_json).unwrap(),
        )
        .unwrap();

        let mut hostile_env: BTreeMap<String, String> = std::env::vars()
            .filter(|(k, _)| !k.eq_ignore_ascii_case("PATH"))
            .collect();
        let sys32 =
            PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
                .join("System32");
        let cmake_dir = cmake_exe.parent().unwrap().to_path_buf();
        hostile_env.insert(
            "PATH".into(),
            std::env::join_paths([gcc_b.bin_dir().unwrap(), &cmake_dir, &sys32])
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        );

        let run_with_policy = |task_no: u64, policy: BuildDirIsolationPolicy| {
            let tc =
                ResolvedGnuToolchain::new(Some(gcc_a.clone()), Some(system_ninja.clone()), policy)
                    .with_base_env(hostile_env.clone());
            let ws = ws_dir.clone();
            let cm = cmake_exe.clone();
            async move {
                let insp = inspect_cmake_workspace_with_toolchain(
                    ws.clone(),
                    None,
                    Some(&tc),
                    CancelToken::new(),
                )
                .await
                .unwrap();
                let cfg_p = insp.presets.find_configure_preset("Debug").unwrap().clone();
                let bld_p = insp
                    .presets
                    .build_presets_for_configure("Debug")
                    .first()
                    .copied()
                    .cloned();
                let mut req = CmakeBuildRequest::new(
                    TaskId(task_no),
                    WorkspaceId(1),
                    WorkspaceEpoch(1),
                    BuildActionKind::Build,
                    BuildFrontend::cmake_with_toolchain(cm, tc),
                    ws,
                    cfg_p,
                );
                req.build_preset = bld_p;
                let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
                let (lg_tx, _lg_rx) = mpsc::channel(64);
                run_cmake_build_pipeline(
                    req,
                    BuildDirLockRegistry::new(),
                    CancelToken::new(),
                    ev_tx,
                    lg_tx,
                )
                .await
            }
        };

        let non_isolated = run_with_policy(801, BuildDirIsolationPolicy::PreserveBase).await;
        let isolated = run_with_policy(802, BuildDirIsolationPolicy::AlwaysIsolate).await;

        for (label, out) in [("non-isolated", &non_isolated), ("isolated", &isolated)] {
            assert_eq!(
                out.summary.status,
                BuildStatus::Succeeded,
                "{label} build failed:\ncfg={:?}\nbld_out={:?}\nbld_err={:?}",
                out.configure_result.as_ref().map(|r| r.stderr_lossy()),
                out.build_result.as_ref().map(|r| r.stdout_lossy()),
                out.build_result.as_ref().map(|r| r.stderr_lossy())
            );
            let bld_stdout = out.build_result.as_ref().unwrap().stdout_lossy();
            assert!(
                bld_stdout.contains("main.c"),
                "{label} expected verbose Ninja command output from nativeToolOptions: [\"-v\"]"
            );
            let sub_report =
                std::fs::read_to_string(out.summary.build_dir.join("subbuild_report.txt"))
                    .expect("ExternalProject subbuild_report.txt");
            assert!(sub_report.contains("CFG=cfg_token_42"));
            assert!(sub_report.contains("BLD=cfg_token_42_and_build"));
            let cc_line = sub_report
                .lines()
                .find_map(|l| l.strip_prefix("CC="))
                .expect("CC line");
            let cc_norm = cc_line.replace('/', "\\");
            assert_eq!(
                FilePathKey::from_path(Path::new(&cc_norm)),
                FilePathKey::from_path(&gcc_a.compiler_c),
                "{label} ExternalProject sub-build must pick locked GCC A rather than hostile PATH GCC B"
            );
        }

        let _ = std::fs::remove_dir_all(&root);
    }
}
