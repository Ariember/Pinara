use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::build::{BuildProviderKind, KeilBuildBackendMode, ProviderToolchainPaths};
use crate::error::PinaraError;
use crate::flash::{
    DEFAULT_FLASH_TIMEOUT_SECS, DeviceBackendPreference, FlashOptions, ProbeKind, ProbeSelector,
    is_openocd_target_script,
};
use crate::toolchain::{
    CompilerProfileSpec, ProjectToolchainBinding, looks_like_filesystem_path,
    parse_legacy_toolchain_profile_hint,
};
use crate::workspace::{FilePathKey, strip_windows_verbatim_prefix};

/// Current schema version for `.pinara/project.toml`.
pub const PROJECT_CONFIG_SCHEMA_VERSION: u32 = 1;
/// Current schema version for machine-local `.pinara/local.toml` (unified with `LOCAL_PROJECT_CONFIG_SCHEMA_VERSION`).
pub const PROJECT_LOCAL_CONFIG_SCHEMA_VERSION: u32 = LOCAL_PROJECT_CONFIG_SCHEMA_VERSION;
/// Backward-compatible type alias pointing to the single authoritative `LocalProjectConfig`.
pub type ProjectLocalConfig = LocalProjectConfig;

/// Current schema version for machine-local `.pinara/local.toml`.
pub const LOCAL_PROJECT_CONFIG_SCHEMA_VERSION: u32 = 1;

/// CMake File API stateful query client name owned by Pinara.
pub const PINARA_FILE_API_CLIENT: &str = "client-pinara";

/// Default build provider identifier in `.pinara/project.toml`.
pub const DEFAULT_BUILD_PROVIDER: &str = "cmake";
pub const ESP_IDF_PROVIDER: &str = "esp-idf";
pub const KEIL_UVPROJX_PROVIDER: &str = "keil-uvprojx";
pub const MAKEFILE_PROVIDER: &str = "makefile";

/// Workspace trust gate (Development Plan 4.3 step 4):
/// opening an unknown directory only performs read-only scans and never executes CMake,
/// arbitrary scripts, or query-driver until the user explicitly trusts the project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceTrustState {
    #[default]
    Untrusted,
    Trusted,
}

impl WorkspaceTrustState {
    pub fn is_trusted(self) -> bool {
        matches!(self, WorkspaceTrustState::Trusted)
    }

    pub fn label(self) -> &'static str {
        match self {
            WorkspaceTrustState::Untrusted => crate::tr!("core.project.trust_untrusted_label"),
            WorkspaceTrustState::Trusted => crate::tr!("core.project.trust_trusted_label"),
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            WorkspaceTrustState::Untrusted => crate::tr!("core.project.trust_untrusted_short"),
            WorkspaceTrustState::Trusted => crate::tr!("core.project.trust_trusted_short"),
        }
    }
}

/// Shared project workflow configuration persisted at `<workspace>/.pinara/project.toml`.
///
/// Strictly stores workflow references (`configure_preset`, `target`, `toolchain_profile`, etc.)
/// and NEVER duplicates CMake source lists, macros, or include directories.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectConfig {
    #[serde(default = "default_project_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub build: ProjectBuildConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<ProjectDeviceConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash: Option<ProjectFlashConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug: Option<ProjectDebugConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<ProjectSerialConfig>,
}

fn default_project_schema_version() -> u32 {
    PROJECT_CONFIG_SCHEMA_VERSION
}

impl Default for ProjectConfig {
    fn default() -> Self {
        Self {
            schema_version: PROJECT_CONFIG_SCHEMA_VERSION,
            name: String::new(),
            build: ProjectBuildConfig::default(),
            device: None,
            flash: None,
            debug: None,
            serial: None,
        }
    }
}

impl ProjectConfig {
    pub fn for_workspace_name(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }

    pub fn validate(&self) -> Result<(), PinaraError> {
        if self.schema_version != PROJECT_CONFIG_SCHEMA_VERSION {
            return Err(PinaraError::UnsupportedSchemaVersion {
                kind: crate::tr!("core.project.schema_project_config").to_string(),
                found: self.schema_version,
                supported: PROJECT_CONFIG_SCHEMA_VERSION,
            });
        }
        let provider = self.build.provider.trim();
        if provider.is_empty() {
            return Err(PinaraError::InvalidState(
                crate::tr!("core.project.err_build_provider_empty").to_string(),
            ));
        }
        if BuildProviderKind::parse_str(provider).is_none() {
            return Err(PinaraError::InvalidState(crate::tr!(
                "core.project.err_build_provider_unsupported",
                provider = provider
            )));
        }
        if let Some(project_file) = &self.build.project_file {
            let trimmed_pf = project_file.trim();
            let pf_path = Path::new(trimmed_pf);
            let has_host_or_parent = pf_path.is_absolute()
                || (trimmed_pf.len() >= 2
                    && trimmed_pf.as_bytes()[0].is_ascii_alphabetic()
                    && trimmed_pf.as_bytes()[1] == b':')
                || trimmed_pf.starts_with("\\\\")
                || pf_path
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir));
            if has_host_or_parent {
                return Err(PinaraError::InvalidState(crate::tr!(
                    "core.project.err_project_toolchain_contains_path",
                    field = "build.project_file",
                    value = project_file
                )));
            }
        }
        if let Some(device) = &self.device {
            if let Some(script) = &device.openocd_target
                && !is_openocd_target_script(script)
            {
                return Err(PinaraError::InvalidState(
                    crate::tr!("core.project.err_openocd_target").into(),
                ));
            }
            if device.adapter_speed_khz == Some(0) {
                return Err(PinaraError::InvalidState(
                    crate::tr!("core.project.err_adapter_speed").into(),
                ));
            }
        }
        if self
            .flash
            .as_ref()
            .is_some_and(|flash| flash.timeout_secs < 5)
        {
            return Err(PinaraError::InvalidState(
                crate::tr!("core.project.err_flash_timeout").into(),
            ));
        }
        if let Some(flash) = &self.flash
            && let Some(raw_path) = flash.image_path.as_deref()
        {
            let trimmed = raw_path.trim();
            if trimmed.is_empty() {
                return Err(PinaraError::InvalidState(
                    crate::tr!("core.project.err_flash_image_path_empty").to_string(),
                ));
            }
            let fmt = flash
                .image_format
                .or_else(|| crate::artifact::FlashImageFormat::infer_from_path(Path::new(trimmed)))
                .ok_or_else(|| {
                    PinaraError::InvalidState(crate::tr!(
                        "core.project.err_flash_image_format_unknown",
                        path = trimmed
                    ))
                })?;
            if fmt == crate::artifact::FlashImageFormat::RawBin
                && flash.image_base_address.is_none()
            {
                return Err(PinaraError::InvalidState(
                    crate::tr!("core.project.err_flash_bin_requires_base_address").to_string(),
                ));
            }
        }
        if let Some(legacy_profile) = &self.build.toolchain_profile
            && looks_like_filesystem_path(legacy_profile)
        {
            return Err(PinaraError::InvalidState(crate::tr!(
                "core.project.err_project_toolchain_contains_path",
                field = "build.toolchain_profile",
                value = legacy_profile
            )));
        }
        if let Some(binding) = &self.build.toolchain {
            binding.validate_no_local_paths("build.toolchain")?;
        }
        for (target_key, binding) in &self.build.target_toolchains {
            if looks_like_filesystem_path(target_key) {
                return Err(PinaraError::InvalidState(crate::tr!(
                    "core.project.err_project_toolchain_contains_path",
                    field = "build.target_toolchains.<key>",
                    value = target_key
                )));
            }
            binding.validate_no_local_paths(&format!("build.target_toolchains.{target_key}"))?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectBuildConfig {
    #[serde(default = "default_build_provider")]
    pub provider: String,
    /// Workspace-relative project description file (e.g. `"CMakeLists.txt"`, `"MDK-ARM/Demo.uvprojx"`, `"Makefile"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configure_preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolchain_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keil_backend: Option<KeilBuildBackendMode>,
    /// Portable project-default toolchain requirement (`family`, `preferred_version_prefix`, `required_packs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolchain: Option<ProjectToolchainBinding>,
    /// Portable per-Target toolchain requirements (keyed by target name).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub target_toolchains: BTreeMap<String, ProjectToolchainBinding>,
}

impl ProjectBuildConfig {
    pub fn provider_kind(&self) -> Option<BuildProviderKind> {
        BuildProviderKind::parse_str(&self.provider)
    }

    pub fn set_provider_kind(&mut self, kind: BuildProviderKind) {
        self.provider = kind.as_str().to_string();
    }

    pub fn is_esp_idf(&self) -> bool {
        self.provider_kind() == Some(BuildProviderKind::EspIdf)
    }

    pub fn is_keil(&self) -> bool {
        self.provider_kind() == Some(BuildProviderKind::KeilUvprojx)
    }

    pub fn is_makefile(&self) -> bool {
        self.provider_kind() == Some(BuildProviderKind::Makefile)
    }

    /// Migrates a legacy v0.1 `[build].toolchain_profile` field into portable `toolchain`
    /// semantics plus machine-local `.pinara/local.toml` overrides without losing user intent.
    pub fn migrate_legacy_toolchain_into(&mut self, local: &mut LocalProjectConfig) -> bool {
        let Some(raw) = self.toolchain_profile.clone() else {
            return false;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            self.toolchain_profile = None;
            return true;
        }
        if looks_like_filesystem_path(trimmed) {
            local
                .compiler_path_overrides
                .entry("default".to_string())
                .or_insert_with(|| PathBuf::from(trimmed));
            self.toolchain_profile = None;
            return true;
        }
        if let Some((binding, local_hint)) = parse_legacy_toolchain_profile_hint(trimmed) {
            if self.toolchain.is_none() {
                self.toolchain = Some(binding);
            }
            if local.toolchain_profile.is_none()
                && let Some(pid) = local_hint
            {
                local.toolchain_profile = Some(pid);
            }
            self.toolchain_profile = None;
            return true;
        }
        false
    }
}

fn default_build_provider() -> String {
    DEFAULT_BUILD_PROVIDER.to_string()
}

impl Default for ProjectBuildConfig {
    fn default() -> Self {
        Self {
            provider: default_build_provider(),
            project_file: None,
            configure_preset: None,
            target: None,
            toolchain_profile: None,
            keil_backend: None,
            toolchain: None,
            target_toolchains: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProjectDeviceConfig {
    /// Decoupled target chip ID or part number (e.g. `"stm32f103_md"` or `"STM32F407VETx"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chip: Option<String>,
    /// Legacy v0.1 combined board+probe profile ID (e.g. `"stm32f103_md_stlink"`), kept for compatibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Optional device backend routing preference (`auto`, `open_ocd`, `cube_programmer_cli`, `py_ocd_pack`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<DeviceBackendPreference>,
    /// Script relative to the selected OpenOCD installation's scripts directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openocd_target: Option<String>,
    /// Leave unset to use the backend's default probe speed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_speed_khz: Option<u32>,
    /// Optional CMSIS-Pack `.pack` or pack folder reference for `pyOCD` `.FLM` support.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack: Option<PathBuf>,
    /// Optional external Flash loader (`.stldr`) path for ST-LINK `CubeProgrammer` programming.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_loader: Option<PathBuf>,
}

impl ProjectDeviceConfig {
    /// Returns the configured chip identifier (`chip` preferred over legacy `profile`).
    pub fn effective_chip_or_profile(&self) -> Option<&str> {
        self.chip
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.profile.as_deref().filter(|s| !s.trim().is_empty()))
    }

    /// When ONLY a legacy `profile` (`*_stlink` / `*_cmsis_dap`) is configured without `chip`,
    /// returns the legacy implied `ProbeKind`. When decoupled `chip` is set, returns `None` so
    /// ST-LINK and CMSIS-DAP probes can be hot-swapped freely without editing `.pinara/project.toml`.
    pub fn legacy_pinned_probe_kind(&self) -> Option<ProbeKind> {
        if self.chip.as_deref().is_some_and(|s| !s.trim().is_empty()) {
            return None;
        }
        let legacy = self.profile.as_deref()?.trim();
        crate::flash::find_device_profile(legacy).map(|p| p.probe_kind)
    }
}

/// Machine-local probe selection stored inside `<workspace>/.pinara/local.toml` (gitignored, §5.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalProbePreference {
    pub probe_kind: ProbeKind,
    #[serde(default, alias = "serial", skip_serializing_if = "Option::is_none")]
    pub raw_serial: Option<String>,
}

impl LocalProbePreference {
    pub fn from_selector(selector: &ProbeSelector) -> Self {
        Self {
            probe_kind: selector.probe_kind,
            raw_serial: selector.raw_serial_str().map(str::to_owned),
        }
    }

    pub fn to_selector(&self) -> ProbeSelector {
        match self.raw_serial.as_deref() {
            Some(sn) if !sn.trim().is_empty() => ProbeSelector::with_serial(self.probe_kind, sn),
            _ => ProbeSelector::any(self.probe_kind),
        }
    }
}

/// Machine-local workspace overrides persisted at `<workspace>/.pinara/local.toml` (§5.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalProjectConfig {
    #[serde(default = "default_local_project_schema_version")]
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<LocalProbePreference>,
    /// Workspace-default local `CompilerProfileSpec::profile_id` override on this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolchain_profile: Option<String>,
    /// Per-target local `CompilerProfileSpec::profile_id` overrides on this machine.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub target_toolchain_profiles: BTreeMap<String, String>,
    /// Optional workspace-local compiler executable/root path overrides keyed by target or `"default"`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub compiler_path_overrides: BTreeMap<String, PathBuf>,
    /// Optional remembered probe serial for this workspace on this machine (reusable by `F2-01` / `F2-02`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_serial: Option<String>,
    #[serde(default, skip_serializing_if = "ProviderToolchainPaths::is_empty")]
    pub toolchains: ProviderToolchainPaths,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_override: Option<DeviceBackendPreference>,
    /// Preserves other machine-local sections (e.g. `[toolchain]`, `[build]`) written by sibling subsystems.
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra_sections: BTreeMap<String, serde_json::Value>,
}

const fn default_local_project_schema_version() -> u32 {
    LOCAL_PROJECT_CONFIG_SCHEMA_VERSION
}

impl Default for LocalProjectConfig {
    fn default() -> Self {
        Self {
            schema_version: LOCAL_PROJECT_CONFIG_SCHEMA_VERSION,
            probe: None,
            toolchain_profile: None,
            target_toolchain_profiles: BTreeMap::new(),
            compiler_path_overrides: BTreeMap::new(),
            probe_serial: None,
            toolchains: ProviderToolchainPaths::default(),
            backend_override: None,
            extra_sections: BTreeMap::new(),
        }
    }
}

impl LocalProjectConfig {
    pub fn validate(&self) -> Result<(), PinaraError> {
        if self.schema_version != LOCAL_PROJECT_CONFIG_SCHEMA_VERSION {
            return Err(PinaraError::UnsupportedSchemaVersion {
                kind: crate::tr!("core.project.schema_local_project_config").to_string(),
                found: self.schema_version,
                supported: LOCAL_PROJECT_CONFIG_SCHEMA_VERSION,
            });
        }
        if let Some(pref) = &self.probe {
            pref.to_selector().validate()?;
        }
        Ok(())
    }

    pub fn remembered_selector(&self) -> Option<ProbeSelector> {
        self.probe.as_ref().map(LocalProbePreference::to_selector)
    }

    pub fn set_probe(&mut self, selector: &ProbeSelector) {
        self.probe = Some(LocalProbePreference::from_selector(selector));
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectFlashConfig {
    #[serde(default = "default_true")]
    pub verify: bool,
    #[serde(default = "default_true")]
    pub run_after_flash: bool,
    #[serde(default = "default_flash_timeout")]
    pub timeout_secs: u32,
    /// Optional post-build/signed programming image path (relative to `build_dir` or `workspace_root`)
    /// bound alongside the symbol `.elf`/`.axf` (`D2-02` §5.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_format: Option<crate::artifact::FlashImageFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_base_address: Option<u64>,
}

const fn default_flash_timeout() -> u32 {
    DEFAULT_FLASH_TIMEOUT_SECS as u32
}

impl ProjectFlashConfig {
    pub fn options(&self, run_after_flash_override: Option<bool>) -> FlashOptions {
        FlashOptions {
            verify: self.verify,
            reset_and_run: run_after_flash_override.unwrap_or(self.run_after_flash),
            timeout_secs: self.timeout_secs.into(),
            ..Default::default()
        }
    }
}

impl Default for ProjectFlashConfig {
    fn default() -> Self {
        Self {
            verify: true,
            run_after_flash: true,
            timeout_secs: default_flash_timeout(),
            image_path: None,
            image_format: None,
            image_base_address: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectDebugConfig {
    #[serde(default = "default_debug_backend")]
    pub backend: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_at: Option<String>,
}

impl Default for ProjectDebugConfig {
    fn default() -> Self {
        Self {
            backend: default_debug_backend(),
            stop_at: Some("main".to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSerialConfig {
    #[serde(default = "default_baud_rate")]
    pub baud_rate: u32,
    #[serde(default = "default_data_bits")]
    pub data_bits: u8,
    #[serde(default = "default_parity")]
    pub parity: String,
    #[serde(default = "default_stop_bits")]
    pub stop_bits: u8,
}

impl Default for ProjectSerialConfig {
    fn default() -> Self {
        Self {
            baud_rate: default_baud_rate(),
            data_bits: default_data_bits(),
            parity: default_parity(),
            stop_bits: default_stop_bits(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_debug_backend() -> String {
    "gdb-mi".to_string()
}

fn default_baud_rate() -> u32 {
    115_200
}

fn default_data_bits() -> u8 {
    8
}

fn default_parity() -> String {
    "none".to_string()
}

fn default_stop_bits() -> u8 {
    1
}

/// Origin of a preset entry across `CMakePresets.json`, `CMakeUserPresets.json`, or `include`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CmakePresetOrigin {
    EspIdf,
    ProjectPresets,
    UserPresets,
    IncludedFile { path: PathBuf },
}

impl CmakePresetOrigin {
    pub fn badge_label(&self) -> String {
        match self {
            CmakePresetOrigin::EspIdf => "ESP-IDF".to_owned(),
            CmakePresetOrigin::ProjectPresets => "CMakePresets.json".to_string(),
            CmakePresetOrigin::UserPresets => "CMakeUserPresets.json".to_string(),
            CmakePresetOrigin::IncludedFile { path } => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                format!("include: {name}")
            }
        }
    }
}

/// Evaluation outcome of a preset's optional `condition` object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CmakePresetConditionStatus {
    AlwaysEnabled,
    Satisfied,
    Unsatisfied { reason: String },
    Indeterminate { reason: String },
}

impl CmakePresetConditionStatus {
    pub fn is_enabled(&self) -> bool {
        matches!(
            self,
            CmakePresetConditionStatus::AlwaysEnabled
                | CmakePresetConditionStatus::Satisfied
                | CmakePresetConditionStatus::Indeterminate { .. }
        )
    }

    pub fn badge_label(&self) -> &'static str {
        match self {
            CmakePresetConditionStatus::AlwaysEnabled => {
                crate::tr!("core.project.preset_cond_available")
            }
            CmakePresetConditionStatus::Satisfied => {
                crate::tr!("core.project.preset_cond_satisfied")
            }
            CmakePresetConditionStatus::Unsatisfied { .. } => {
                crate::tr!("core.project.preset_cond_unsatisfied")
            }
            CmakePresetConditionStatus::Indeterminate { .. } => {
                crate::tr!("core.project.preset_cond_indeterminate")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CmakeCacheVariable {
    pub value: Option<String>,
    pub var_type: Option<String>,
}

/// Resolved CMake `configurePreset` with inheritance, macro expansion, and source tracking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CmakeConfigurePreset {
    /// Exact preset name (case preserved per CMake specification).
    pub name: String,
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub hidden: bool,
    pub origin: CmakePresetOrigin,
    pub source_file: PathBuf,
    pub inherits_chain: Vec<String>,
    pub generator: Option<String>,
    pub binary_dir_raw: Option<String>,
    pub binary_dir: Option<PathBuf>,
    pub toolchain_file_raw: Option<String>,
    pub toolchain_file: Option<PathBuf>,
    pub cache_variables: BTreeMap<String, CmakeCacheVariable>,
    pub environment: BTreeMap<String, Option<String>>,
    pub condition_status: CmakePresetConditionStatus,
    pub issues: Vec<String>,
}

impl CmakeConfigurePreset {
    pub fn is_selectable(&self) -> bool {
        !self.hidden && self.condition_status.is_enabled()
    }

    pub fn effective_label(&self) -> &str {
        self.display_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&self.name)
    }

    pub fn build_type(&self) -> Option<&str> {
        self.cache_variables
            .get("CMAKE_BUILD_TYPE")
            .and_then(|v| v.value.as_deref())
    }

    pub fn exports_compile_commands(&self) -> Option<bool> {
        let raw = self
            .cache_variables
            .get("CMAKE_EXPORT_COMPILE_COMMANDS")
            .and_then(|v| v.value.as_deref())?;
        parse_cmake_bool(raw)
    }
}

/// Resolved CMake `buildPreset` associated with a `configurePreset`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CmakeBuildPreset {
    pub name: String,
    pub display_name: Option<String>,
    pub hidden: bool,
    pub configure_preset: Option<String>,
    pub targets: Vec<String>,
    pub configuration: Option<String>,
    #[serde(default = "default_inherit_configure_env")]
    pub inherit_configure_environment: bool,
    #[serde(default)]
    pub environment: BTreeMap<String, Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jobs: Option<u32>,
    #[serde(default)]
    pub clean_first: bool,
    #[serde(default)]
    pub verbose: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub native_tool_options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve_package_references: Option<String>,
    pub origin: CmakePresetOrigin,
    pub condition_status: CmakePresetConditionStatus,
}

const fn default_inherit_configure_env() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresetIssueSeverity {
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CmakePresetIssue {
    pub severity: PresetIssueSeverity,
    pub file: PathBuf,
    pub preset_name: Option<String>,
    pub message: String,
}

/// Read-only catalog of presets discovered from `CMakePresets.json` / `CMakeUserPresets.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CmakePresetCatalog {
    pub source_dir: PathBuf,
    pub project_presets_path: PathBuf,
    pub user_presets_path: PathBuf,
    pub has_project_presets: bool,
    pub has_user_presets: bool,
    pub project_presets_version: Option<u32>,
    pub user_presets_version: Option<u32>,
    pub configure_presets: Vec<CmakeConfigurePreset>,
    pub build_presets: Vec<CmakeBuildPreset>,
    pub issues: Vec<CmakePresetIssue>,
}

impl CmakePresetCatalog {
    pub fn empty(source_dir: &Path) -> Self {
        let clean = strip_windows_verbatim_prefix(source_dir);
        Self {
            project_presets_path: clean.join("CMakePresets.json"),
            user_presets_path: clean.join("CMakeUserPresets.json"),
            source_dir: clean,
            has_project_presets: false,
            has_user_presets: false,
            project_presets_version: None,
            user_presets_version: None,
            configure_presets: Vec::new(),
            build_presets: Vec::new(),
            issues: Vec::new(),
        }
    }

    pub fn visible_configure_presets(&self) -> Vec<&CmakeConfigurePreset> {
        self.configure_presets
            .iter()
            .filter(|p| !p.hidden)
            .collect()
    }

    pub fn selectable_configure_presets(&self) -> Vec<&CmakeConfigurePreset> {
        self.configure_presets
            .iter()
            .filter(|p| p.is_selectable())
            .collect()
    }

    /// Exact case-preserving lookup of a visible configure preset.
    pub fn find_configure_preset(&self, name: &str) -> Option<&CmakeConfigurePreset> {
        self.configure_presets
            .iter()
            .find(|p| !p.hidden && p.name == name)
    }

    /// Selects the preferred default configure preset:
    /// prefers an enabled preset named `Debug` if present, otherwise the first selectable preset.
    pub fn default_configure_preset(&self) -> Option<&CmakeConfigurePreset> {
        let selectable = self.selectable_configure_presets();
        selectable
            .iter()
            .copied()
            .find(|p| p.name == "Debug")
            .or_else(|| selectable.first().copied())
    }

    pub fn build_presets_for_configure(&self, configure_name: &str) -> Vec<&CmakeBuildPreset> {
        self.build_presets
            .iter()
            .filter(|bp| !bp.hidden && bp.configure_preset.as_deref() == Some(configure_name))
            .collect()
    }

    pub fn has_errors(&self) -> bool {
        self.issues
            .iter()
            .any(|i| i.severity == PresetIssueSeverity::Error)
    }
}

/// Parameters for generating or structurally merging a minimal `CMakePresets.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MinimalPresetSpec {
    pub preset_name: String,
    pub build_type: String,
    pub generator: String,
    pub binary_dir: String,
    pub toolchain_file: Option<String>,
    pub export_compile_commands: bool,
}

impl Default for MinimalPresetSpec {
    fn default() -> Self {
        Self {
            preset_name: "Debug".to_string(),
            build_type: "Debug".to_string(),
            generator: "Ninja".to_string(),
            binary_dir: "${sourceDir}/build/${presetName}".to_string(),
            toolchain_file: None,
            export_compile_commands: true,
        }
    }
}

/// Reviewable preview of a minimal `CMakePresets.json` creation or structured merge.
/// Never written until the user explicitly confirms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MinimalPresetPreview {
    pub target_path: PathBuf,
    /// Exact contents reviewed before merging, or `None` when the file was absent.
    pub source_contents: Option<String>,
    pub spec: MinimalPresetSpec,
    pub will_merge_existing: bool,
    pub added_preset_names: Vec<String>,
    pub preserved_existing_presets: Vec<String>,
    pub json_preview: String,
}

/// CMake File API target type (`codemodel-v2` target `type` field).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CmakeTargetType {
    Executable,
    StaticLibrary,
    SharedLibrary,
    ModuleLibrary,
    ObjectLibrary,
    Utility,
    InterfaceLibrary,
    Unknown(String),
}

impl CmakeTargetType {
    pub fn from_file_api_str(raw: &str) -> Self {
        match raw {
            "EXECUTABLE" => CmakeTargetType::Executable,
            "STATIC_LIBRARY" => CmakeTargetType::StaticLibrary,
            "SHARED_LIBRARY" => CmakeTargetType::SharedLibrary,
            "MODULE_LIBRARY" => CmakeTargetType::ModuleLibrary,
            "OBJECT_LIBRARY" => CmakeTargetType::ObjectLibrary,
            "UTILITY" => CmakeTargetType::Utility,
            "INTERFACE_LIBRARY" => CmakeTargetType::InterfaceLibrary,
            other => CmakeTargetType::Unknown(other.to_string()),
        }
    }

    pub fn is_executable(&self) -> bool {
        matches!(self, CmakeTargetType::Executable)
    }

    pub fn label(&self) -> &str {
        match self {
            CmakeTargetType::Executable => crate::tr!("core.project.target_executable"),
            CmakeTargetType::StaticLibrary => crate::tr!("core.project.target_static_lib"),
            CmakeTargetType::SharedLibrary => crate::tr!("core.project.target_shared_lib"),
            CmakeTargetType::ModuleLibrary => crate::tr!("core.project.target_module_lib"),
            CmakeTargetType::ObjectLibrary => crate::tr!("core.project.target_object_lib"),
            CmakeTargetType::Utility => crate::tr!("core.project.target_utility"),
            CmakeTargetType::InterfaceLibrary => crate::tr!("core.project.target_interface_lib"),
            CmakeTargetType::Unknown(raw) => raw.as_str(),
        }
    }
}

/// Resolved output artifact returned by CMake File API `target-*.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CmakeArtifactModel {
    /// Raw path reported by File API (usually relative to `build_dir`).
    pub relative_path: String,
    /// Full normalized path on disk.
    pub full_path: PathBuf,
    /// Observed existence on disk when the File API snapshot was read.
    pub exists_on_disk: bool,
    /// True when extension is `.elf` / `.axf` / `.out` or executable without extension.
    pub is_elf_candidate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CmakeIncludePath {
    pub path: PathBuf,
    pub is_system: bool,
}

/// Read-only compile group semantics reported by CMake File API (for explainability).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CmakeCompileGroupModel {
    pub language: String,
    pub defines: Vec<String>,
    pub includes: Vec<CmakeIncludePath>,
    pub flags: Vec<String>,
    pub sysroot: Option<PathBuf>,
    pub source_count: usize,
}

/// Real CMake target parsed by following `index-*.json` -> `codemodel-v2` -> `target-*.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CmakeTargetModel {
    /// Stable File API target ID (e.g. `pinara_minimal.elf::@6890427a1f51a3e7e1df`).
    pub id: String,
    pub name: String,
    pub name_on_disk: Option<String>,
    pub target_type: CmakeTargetType,
    pub configuration: String,
    pub defined_in: Option<String>,
    pub artifacts: Vec<CmakeArtifactModel>,
    pub primary_artifact: Option<CmakeArtifactModel>,
    pub sources: Vec<String>,
    pub compile_groups: Vec<CmakeCompileGroupModel>,
    pub link_language: Option<String>,
    pub link_flags: Vec<String>,
    pub dependency_ids: Vec<String>,
}

impl CmakeTargetModel {
    pub fn is_executable(&self) -> bool {
        self.target_type.is_executable()
    }

    pub fn unique_defines(&self) -> Vec<String> {
        let mut out = Vec::new();
        for group in &self.compile_groups {
            for def in &group.defines {
                if !out.contains(def) {
                    out.push(def.clone());
                }
            }
        }
        out
    }

    pub fn unique_include_dirs(&self) -> Vec<CmakeIncludePath> {
        let mut seen = Vec::new();
        let mut out = Vec::new();
        for group in &self.compile_groups {
            for inc in &group.includes {
                let key = FilePathKey::from_path(&inc.path);
                if !seen.contains(&key) {
                    seen.push(key);
                    out.push(inc.clone());
                }
            }
        }
        out
    }
}

/// Compiler toolchain actually resolved by CMake (`toolchains-v1-*.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CmakeToolchainEntry {
    pub language: String,
    pub compiler_path: Option<PathBuf>,
    pub compiler_id: Option<String>,
    pub compiler_version: Option<String>,
    pub implicit_include_dirs: Vec<PathBuf>,
}

/// Comparison result between the compiler actually resolved by CMake File API and the user's
/// selected Arm GCC from `R-02` (Development Plan 4.2: display discrepancy, never silently mutate PATH).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolchainConsistencyStatus {
    Matched {
        language: String,
        compiler_path: PathBuf,
    },
    Mismatch {
        language: String,
        cmake_compiler: PathBuf,
        selected_tool_path: PathBuf,
        detail: String,
    },
    NoConfiguredTool {
        language: String,
        cmake_compiler: PathBuf,
    },
    NoCmakeCompiler {
        detail: String,
    },
}

impl ToolchainConsistencyStatus {
    pub fn is_mismatch(&self) -> bool {
        matches!(self, ToolchainConsistencyStatus::Mismatch { .. })
    }
}

/// Comprehensive post-configure verification comparing CMake File API (`toolchains-v1` C/CXX/ASM
/// and `cache-v2` `CMAKE_MAKE_PROGRAM`) against Pinara's locked GNU toolchain suite (`T2-03` §2.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmakeToolchainVerification {
    pub c_status: ToolchainConsistencyStatus,
    pub cxx_status: Option<ToolchainConsistencyStatus>,
    pub asm_status: Option<ToolchainConsistencyStatus>,
    pub make_program_actual: Option<PathBuf>,
    pub make_program_expected: Option<PathBuf>,
    pub make_program_matched: Option<bool>,
}

impl CmakeToolchainVerification {
    pub fn is_fully_consistent(&self) -> bool {
        !self.c_status.is_mismatch()
            && !self
                .cxx_status
                .as_ref()
                .is_some_and(ToolchainConsistencyStatus::is_mismatch)
            && !self
                .asm_status
                .as_ref()
                .is_some_and(ToolchainConsistencyStatus::is_mismatch)
            && self.make_program_matched != Some(false)
    }

    pub fn discrepancy_messages(&self) -> Vec<String> {
        let mut msgs = Vec::new();
        for status in [
            Some(&self.c_status),
            self.cxx_status.as_ref(),
            self.asm_status.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if let ToolchainConsistencyStatus::Mismatch { detail, .. } = status {
                msgs.push(detail.clone());
            }
        }
        if self.make_program_matched == Some(false)
            && let Some(expected) = &self.make_program_expected
        {
            match &self.make_program_actual {
                Some(actual) => msgs.push(crate::tr!(
                    "core.project.make_program_mismatch_detail",
                    actual = actual.display(),
                    expected = expected.display()
                )),
                None => msgs.push(crate::tr!(
                    "core.project.make_program_missing_detail",
                    expected = expected.display()
                )),
            }
        }
        msgs
    }
}

/// Inspection summary of `<build_dir>/compile_commands.json` for `L-03` (clangd).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CmakeCompileCommandsStatus {
    pub path: PathBuf,
    pub exists: bool,
    pub byte_len: u64,
    pub entry_count: usize,
    /// Files that appear with multiple conflicting compile commands in the same database.
    pub conflicting_files: Vec<String>,
    /// Local compiler matches for editor-only binding. Never trust paths from a saved snapshot.
    #[serde(skip)]
    pub editor_query_drivers: Vec<PathBuf>,
    pub parse_error: Option<String>,
}

impl CmakeCompileCommandsStatus {
    pub fn missing(build_dir: &Path) -> Self {
        Self {
            path: strip_windows_verbatim_prefix(build_dir).join("compile_commands.json"),
            exists: false,
            byte_len: 0,
            entry_count: 0,
            conflicting_files: Vec::new(),
            editor_query_drivers: Vec::new(),
            parse_error: None,
        }
    }

    pub fn is_ready_for_clangd(&self) -> bool {
        self.exists && self.parse_error.is_none() && self.entry_count > 0
    }
}

/// Verified snapshot parsed strictly by following `client-pinara` reply `index-*.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CmakeFileApiSnapshot {
    pub client_name: String,
    pub index_file: String,
    pub cmake_version: String,
    pub cmake_executable: Option<PathBuf>,
    pub generator_name: String,
    pub generator_multi_config: bool,
    pub source_dir: PathBuf,
    pub build_dir: PathBuf,
    pub configure_preset: Option<String>,
    pub configurations: Vec<String>,
    pub targets: Vec<CmakeTargetModel>,
    pub toolchains: Vec<CmakeToolchainEntry>,
    pub cache_summary: BTreeMap<String, String>,
    pub cmake_files: Vec<String>,
    pub compile_commands: CmakeCompileCommandsStatus,
    pub warnings: Vec<String>,
}

impl CmakeFileApiSnapshot {
    pub fn executable_targets(&self) -> Vec<&CmakeTargetModel> {
        self.targets.iter().filter(|t| t.is_executable()).collect()
    }

    /// Finds a target by exact stable File API ID or exact target name.
    pub fn find_target(&self, name_or_id: &str) -> Option<&CmakeTargetModel> {
        self.targets
            .iter()
            .find(|t| t.id == name_or_id)
            .or_else(|| self.targets.iter().find(|t| t.name == name_or_id))
    }

    /// Resolves the active executable target:
    /// - If `configured_target` is set, looks up that exact executable target (returns `None` if missing).
    /// - If `configured_target` is `None`, defaults to the first executable target.
    pub fn resolve_selected_target(
        &self,
        configured_target: Option<&str>,
    ) -> Option<&CmakeTargetModel> {
        self.resolve_selected_target_in_configuration(configured_target, None)
    }

    /// Restricts executable selection to the configuration used by the build command.
    pub fn resolve_selected_target_in_configuration(
        &self,
        configured_target: Option<&str>,
        configuration: Option<&str>,
    ) -> Option<&CmakeTargetModel> {
        self.targets.iter().find(|target| {
            target.is_executable()
                && configuration.is_none_or(|value| target.configuration == value)
                && configured_target.is_none_or(|value| target.id == value || target.name == value)
        })
    }

    /// Compares CMake's actual C (or C++ fallback) compiler from `toolchains-v1` against
    /// the Arm GCC path selected in `R-02`.
    pub fn check_arm_gcc_consistency(
        &self,
        selected_arm_gcc: Option<&Path>,
    ) -> ToolchainConsistencyStatus {
        let cmake_tc = self
            .toolchains
            .iter()
            .find(|t| t.language.eq_ignore_ascii_case("C") && t.compiler_path.is_some())
            .or_else(|| {
                self.toolchains
                    .iter()
                    .find(|t| t.language.eq_ignore_ascii_case("CXX") && t.compiler_path.is_some())
            });

        let Some(tc) = cmake_tc else {
            return ToolchainConsistencyStatus::NoCmakeCompiler {
                detail: crate::tr!("core.project.toolchain_no_cmake_compiler").to_string(),
            };
        };

        let cmake_compiler = tc.compiler_path.clone().unwrap_or_default();
        let Some(selected) = selected_arm_gcc else {
            return ToolchainConsistencyStatus::NoConfiguredTool {
                language: tc.language.clone(),
                cmake_compiler,
            };
        };

        let cmake_key = FilePathKey::from_path(&cmake_compiler);
        let selected_key = FilePathKey::from_path(selected);
        if cmake_key == selected_key {
            ToolchainConsistencyStatus::Matched {
                language: tc.language.clone(),
                compiler_path: cmake_compiler,
            }
        } else {
            ToolchainConsistencyStatus::Mismatch {
                language: tc.language.clone(),
                detail: crate::tr!(
                    "core.project.toolchain_mismatch_detail",
                    language = tc.language,
                    cmake_compiler = cmake_compiler.display(),
                    selected = selected.display()
                ),
                cmake_compiler,
                selected_tool_path: strip_windows_verbatim_prefix(selected),
            }
        }
    }

    /// Post-configure verification (`T2-03` §2.2 item 4): checks `toolchains-v1` C/C++/ASM compiler
    /// paths AND `cache-v2` `CMAKE_MAKE_PROGRAM` against the locked `CompilerProfileSpec` & `Ninja`.
    pub fn verify_gnu_toolchain_consistency(
        &self,
        expected_profile: Option<&CompilerProfileSpec>,
        expected_ninja: Option<&Path>,
    ) -> CmakeToolchainVerification {
        let c_status =
            self.check_arm_gcc_consistency(expected_profile.map(|p| p.compiler_c.as_path()));

        let cxx_status = self
            .toolchains
            .iter()
            .find(|t| t.language.eq_ignore_ascii_case("CXX") && t.compiler_path.is_some())
            .map(|tc| {
                let actual = tc.compiler_path.clone().unwrap_or_default();
                match expected_profile {
                    Some(prof) => {
                        let fallback_cxx =
                            prof.bin_dir()
                                .unwrap_or(&prof.root_dir)
                                .join(if cfg!(windows) {
                                    "arm-none-eabi-g++.exe"
                                } else {
                                    "arm-none-eabi-g++"
                                });
                        let exp = prof.compiler_cxx.as_deref().unwrap_or(&fallback_cxx);
                        compare_language_compiler(&tc.language, actual, exp)
                    }
                    None => ToolchainConsistencyStatus::NoConfiguredTool {
                        language: tc.language.clone(),
                        cmake_compiler: actual,
                    },
                }
            });

        // In Arm GNU CMake projects, `ASM` is validly driven by either `arm-none-eabi-gcc` or `arm-none-eabi-as`.
        let asm_status = self
            .toolchains
            .iter()
            .find(|t| t.language.eq_ignore_ascii_case("ASM") && t.compiler_path.is_some())
            .map(|tc| {
                let actual = tc.compiler_path.clone().unwrap_or_default();
                if let Some(prof) = expected_profile {
                    let actual_key = FilePathKey::from_path(&actual);
                    let matches_c = actual_key == FilePathKey::from_path(&prof.compiler_c);
                    let matches_as = actual_key == FilePathKey::from_path(&prof.assembler);
                    if matches_c || matches_as {
                        ToolchainConsistencyStatus::Matched {
                            language: tc.language.clone(),
                            compiler_path: actual,
                        }
                    } else {
                        compare_language_compiler(&tc.language, actual, &prof.compiler_c)
                    }
                } else {
                    ToolchainConsistencyStatus::NoConfiguredTool {
                        language: tc.language.clone(),
                        cmake_compiler: actual,
                    }
                }
            });

        let make_program_actual = self
            .cache_summary
            .get("CMAKE_MAKE_PROGRAM")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|raw| {
                let normalized = if cfg!(windows) {
                    raw.replace('/', "\\")
                } else {
                    raw.to_string()
                };
                strip_windows_verbatim_prefix(Path::new(&normalized))
            });

        let is_ninja_gen = self.generator_name.to_ascii_lowercase().contains("ninja");
        let (make_program_expected, make_program_matched) = match (is_ninja_gen, expected_ninja) {
            (true, Some(exp)) => {
                let clean_exp = strip_windows_verbatim_prefix(exp);
                let matched = match &make_program_actual {
                    Some(act) => FilePathKey::from_path(act) == FilePathKey::from_path(&clean_exp),
                    None => false,
                };
                (Some(clean_exp), Some(matched))
            }
            (_, Some(exp)) => (Some(strip_windows_verbatim_prefix(exp)), None),
            (_, None) => (None, None),
        };

        CmakeToolchainVerification {
            c_status,
            cxx_status,
            asm_status,
            make_program_actual,
            make_program_expected,
            make_program_matched,
        }
    }
}

fn compare_language_compiler(
    language: &str,
    cmake_compiler: PathBuf,
    expected: &Path,
) -> ToolchainConsistencyStatus {
    if FilePathKey::from_path(&cmake_compiler) == FilePathKey::from_path(expected) {
        ToolchainConsistencyStatus::Matched {
            language: language.to_string(),
            compiler_path: cmake_compiler,
        }
    } else {
        ToolchainConsistencyStatus::Mismatch {
            language: language.to_string(),
            detail: crate::tr!(
                "core.project.toolchain_mismatch_detail",
                language = language,
                cmake_compiler = cmake_compiler.display(),
                selected = expected.display()
            ),
            cmake_compiler,
            selected_tool_path: strip_windows_verbatim_prefix(expected),
        }
    }
}

/// Parses standard CMake boolean strings (`ON`, `TRUE`, `1`, `YES`, `OFF`, `FALSE`, `0`, `NO`).
pub fn parse_cmake_bool(raw: &str) -> Option<bool> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("ON")
        || trimmed.eq_ignore_ascii_case("TRUE")
        || trimmed.eq_ignore_ascii_case("YES")
        || trimmed == "1"
    {
        return Some(true);
    }
    if trimmed.eq_ignore_ascii_case("OFF")
        || trimmed.eq_ignore_ascii_case("FALSE")
        || trimmed.eq_ignore_ascii_case("NO")
        || trimmed == "0"
    {
        return Some(false);
    }
    None
}

/// Determines whether an artifact path is a likely firmware ELF executable candidate.
pub fn is_elf_artifact_candidate(path: &Path, target_type: &CmakeTargetType) -> bool {
    if !target_type.is_executable() {
        return false;
    }
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) => {
            ext.eq_ignore_ascii_case("elf")
                || ext.eq_ignore_ascii_case("axf")
                || ext.eq_ignore_ascii_case("out")
        }
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_snapshot() -> CmakeFileApiSnapshot {
        CmakeFileApiSnapshot {
            client_name: PINARA_FILE_API_CLIENT.to_string(),
            index_file: "index-2026-12-09T06-59-02-0941.json".to_string(),
            cmake_version: "4.4.2".to_string(),
            cmake_executable: Some(PathBuf::from(r"C:\Program Files\CMake\bin\cmake.exe")),
            generator_name: "Ninja".to_string(),
            generator_multi_config: false,
            source_dir: PathBuf::from(r"E:\code\Pinara\fixtures\projects\stm32_minimal_c"),
            build_dir: PathBuf::from(
                r"E:\code\Pinara\fixtures\projects\stm32_minimal_c\build\Debug",
            ),
            configure_preset: Some("Debug".to_string()),
            configurations: vec!["Debug".to_string()],
            targets: vec![
                CmakeTargetModel {
                    id: "hal_lib::@1234".to_string(),
                    name: "hal_lib".to_string(),
                    name_on_disk: Some("libhal_lib.a".to_string()),
                    target_type: CmakeTargetType::StaticLibrary,
                    configuration: "Debug".to_string(),
                    defined_in: Some("CMakeLists.txt:2".to_string()),
                    artifacts: vec![CmakeArtifactModel {
                        relative_path: "libhal_lib.a".to_string(),
                        full_path: PathBuf::from(r"E:\proj\build\Debug\libhal_lib.a"),
                        exists_on_disk: false,
                        is_elf_candidate: false,
                    }],
                    primary_artifact: None,
                    sources: vec!["hal.c".to_string()],
                    compile_groups: Vec::new(),
                    link_language: None,
                    link_flags: Vec::new(),
                    dependency_ids: Vec::new(),
                },
                CmakeTargetModel {
                    id: "pinara_minimal.elf::@6890427a1f51a3e7e1df".to_string(),
                    name: "pinara_minimal.elf".to_string(),
                    name_on_disk: Some("pinara_minimal.elf".to_string()),
                    target_type: CmakeTargetType::Executable,
                    configuration: "Debug".to_string(),
                    defined_in: Some("CMakeLists.txt:6".to_string()),
                    artifacts: vec![CmakeArtifactModel {
                        relative_path: "pinara_minimal.elf".to_string(),
                        full_path: PathBuf::from(r"E:\proj\build\Debug\pinara_minimal.elf"),
                        exists_on_disk: true,
                        is_elf_candidate: true,
                    }],
                    primary_artifact: Some(CmakeArtifactModel {
                        relative_path: "pinara_minimal.elf".to_string(),
                        full_path: PathBuf::from(r"E:\proj\build\Debug\pinara_minimal.elf"),
                        exists_on_disk: true,
                        is_elf_candidate: true,
                    }),
                    sources: vec!["main.c".to_string()],
                    compile_groups: Vec::new(),
                    link_language: Some("C".to_string()),
                    link_flags: vec!["-mcpu=cortex-m4".to_string()],
                    dependency_ids: vec!["hal_lib::@1234".to_string()],
                },
            ],
            toolchains: vec![CmakeToolchainEntry {
                language: "C".to_string(),
                compiler_path: Some(PathBuf::from(
                    "E:/Toolchains/Arm GNU Toolchain arm-none-eabi/bin/arm-none-eabi-gcc.exe",
                )),
                compiler_id: Some("GNU".to_string()),
                compiler_version: Some("15.3.1".to_string()),
                implicit_include_dirs: Vec::new(),
            }],
            cache_summary: BTreeMap::new(),
            cmake_files: vec!["CMakeLists.txt".to_string()],
            compile_commands: CmakeCompileCommandsStatus {
                path: PathBuf::from(r"E:\proj\build\Debug\compile_commands.json"),
                exists: true,
                byte_len: 655,
                entry_count: 1,
                conflicting_files: Vec::new(),
                editor_query_drivers: Vec::new(),
                parse_error: None,
            },
            warnings: Vec::new(),
        }
    }

    #[test]
    fn flash_settings_validate_and_reach_the_backend() {
        let mut config = ProjectConfig::for_workspace_name("fixture");
        let device = config.device.get_or_insert_default();
        device.chip = Some("Custom M4".into());
        device.openocd_target = Some("target/custom.cfg".into());
        device.adapter_speed_khz = Some(4000);
        let flash = config.flash.get_or_insert_default();
        flash.verify = false;
        flash.run_after_flash = false;
        flash.timeout_secs = 45;
        let options = flash.options(None);
        assert!(!options.verify && !options.reset_and_run);
        assert_eq!(options.timeout_secs, 45);
        assert!(flash.options(Some(true)).reset_and_run);
        assert!(config.validate().is_ok());
        config.flash.as_mut().unwrap().timeout_secs = 4;
        assert!(config.validate().is_err());
        config.flash = None;
        config.device.as_mut().unwrap().adapter_speed_khz = Some(0);
        assert!(config.validate().is_err());
        config.device.as_mut().unwrap().adapter_speed_khz = None;
        config.device.as_mut().unwrap().openocd_target = Some("target/../file.cfg".into());
        assert!(config.validate().is_err());
    }

    #[test]
    fn project_config_validates_schema_version_and_provider() {
        let mut cfg = ProjectConfig::for_workspace_name("stm32_minimal_c");
        cfg.build.configure_preset = Some("Debug".to_string());
        cfg.build.target = Some("pinara_minimal.elf".to_string());
        assert!(cfg.validate().is_ok());

        let mut future = cfg.clone();
        future.schema_version = PROJECT_CONFIG_SCHEMA_VERSION + 1;
        assert!(matches!(
            future.validate(),
            Err(PinaraError::UnsupportedSchemaVersion { found: 2, .. })
        ));

        let mut bad_provider = cfg;
        bad_provider.build.provider = "make-custom".to_string();
        assert!(matches!(
            bad_provider.validate(),
            Err(PinaraError::InvalidState(_))
        ));
    }

    #[test]
    fn file_api_snapshot_selects_executables_and_never_guesses_missing_target() {
        let snapshot = sample_snapshot();
        assert_eq!(snapshot.executable_targets().len(), 1);
        assert_eq!(
            snapshot
                .resolve_selected_target(None)
                .map(|t| t.name.as_str()),
            Some("pinara_minimal.elf")
        );
        assert_eq!(
            snapshot
                .resolve_selected_target(Some("pinara_minimal.elf"))
                .map(|t| t.id.as_str()),
            Some("pinara_minimal.elf::@6890427a1f51a3e7e1df")
        );
        // Static library is not returned as an executable target
        assert!(snapshot.resolve_selected_target(Some("hal_lib")).is_none());
        // Unknown target returns None instead of silently guessing another target
        assert!(
            snapshot
                .resolve_selected_target(Some("nonexistent"))
                .is_none()
        );
    }

    #[test]
    fn file_api_target_selection_restricts_name_id_and_default_to_configuration() {
        let mut snapshot = sample_snapshot();
        let mut release = snapshot.targets[1].clone();
        release.configuration = "Release".to_string();
        snapshot.targets.push(release.clone());
        for selected in [None, Some(release.name.as_str()), Some(release.id.as_str())] {
            assert_eq!(
                snapshot.resolve_selected_target_in_configuration(selected, Some("Release")),
                Some(&release)
            );
            assert!(
                snapshot
                    .resolve_selected_target_in_configuration(selected, Some("Missing"))
                    .is_none()
            );
        }
    }

    #[test]
    fn toolchain_consistency_normalizes_separators_and_flags_mismatches() {
        let snapshot = sample_snapshot();
        let matched = snapshot.check_arm_gcc_consistency(Some(Path::new(
            r"E:\Toolchains\Arm GNU Toolchain arm-none-eabi\bin\arm-none-eabi-gcc.exe",
        )));
        assert!(matches!(
            matched,
            ToolchainConsistencyStatus::Matched { .. }
        ));

        let mismatch = snapshot.check_arm_gcc_consistency(Some(Path::new(
            r"C:\ST\STM32CubeCLT\GNU-tools-for-STM32\bin\arm-none-eabi-gcc.exe",
        )));
        assert!(mismatch.is_mismatch());
    }
}
