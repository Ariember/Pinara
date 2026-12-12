use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::PinaraError;
use crate::packs::CmsisPackIndex;
use crate::toolchain::{
    CompilerFamily, CompilerProfileSpec, HostToolDetection, HostToolKind, KeilMdkInstallation,
    OpenOcdInstallation, StEcosystemReport,
};
use crate::workspace::FilePathKey;

/// Current schema version for the user-level `tools.toml` configuration file (upgraded in v0.2 `T2-01`).
pub const USER_TOOLS_SCHEMA_VERSION: u32 = 2;
/// Legacy v0.1 `tools.toml` schema version supported via automatic lossless migration.
pub const LEGACY_USER_TOOLS_SCHEMA_VERSION_V1: u32 = 1;

/// Default wall-clock timeout (seconds) for probing a single tool's `--version`.
pub const DEFAULT_TOOL_PROBE_TIMEOUT_SECS: u64 = 5;

/// Minimum/maximum allowed probe timeout seconds when loaded from user config.
pub const MIN_TOOL_PROBE_TIMEOUT_SECS: u64 = 1;
pub const MAX_TOOL_PROBE_TIMEOUT_SECS: u64 = 60;

/// External embedded development tools managed by Pinara's toolchain detection & settings UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ToolKind {
    #[serde(rename = "cmake")]
    Cmake,
    #[serde(rename = "ninja")]
    Ninja,
    #[serde(rename = "arm-none-eabi-gcc")]
    ArmGcc,
    #[serde(rename = "arm-none-eabi-gdb")]
    ArmGdb,
    #[serde(rename = "clangd")]
    Clangd,
    #[serde(rename = "openocd")]
    OpenOcd,
}

impl ToolKind {
    pub const ALL: &'static [ToolKind] = &[
        ToolKind::Cmake,
        ToolKind::Ninja,
        ToolKind::ArmGcc,
        ToolKind::ArmGdb,
        ToolKind::Clangd,
        ToolKind::OpenOcd,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            ToolKind::Cmake => "cmake",
            ToolKind::Ninja => "ninja",
            ToolKind::ArmGcc => "arm-none-eabi-gcc",
            ToolKind::ArmGdb => "arm-none-eabi-gdb",
            ToolKind::Clangd => "clangd",
            ToolKind::OpenOcd => "openocd",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            ToolKind::Cmake => "CMake",
            ToolKind::Ninja => "Ninja",
            ToolKind::ArmGcc => "Arm GNU GCC",
            ToolKind::ArmGdb => "Arm GNU GDB",
            ToolKind::Clangd => "clangd (LSP)",
            ToolKind::OpenOcd => "OpenOCD",
        }
    }

    pub const fn executable_name(self) -> &'static str {
        #[cfg(windows)]
        {
            match self {
                ToolKind::Cmake => "cmake.exe",
                ToolKind::Ninja => "ninja.exe",
                ToolKind::ArmGcc => "arm-none-eabi-gcc.exe",
                ToolKind::ArmGdb => "arm-none-eabi-gdb.exe",
                ToolKind::Clangd => "clangd.exe",
                ToolKind::OpenOcd => "openocd.exe",
            }
        }
        #[cfg(not(windows))]
        {
            self.id()
        }
    }

    pub const fn version_args(self) -> &'static [&'static str] {
        match self {
            ToolKind::Cmake
            | ToolKind::Ninja
            | ToolKind::ArmGcc
            | ToolKind::ArmGdb
            | ToolKind::Clangd
            | ToolKind::OpenOcd => &["--version"],
        }
    }

    pub fn role_badge(self) -> &'static str {
        match self {
            ToolKind::Cmake | ToolKind::Ninja | ToolKind::ArmGcc => {
                crate::tr!("core.tools.role_build_core")
            }
            ToolKind::Clangd => crate::tr!("core.tools.role_language_server"),
            ToolKind::OpenOcd => crate::tr!("core.tools.role_flash_debug"),
            ToolKind::ArmGdb => crate::tr!("core.tools.role_source_debug"),
        }
    }

    pub const fn is_required_for_build(self) -> bool {
        matches!(self, ToolKind::Cmake | ToolKind::Ninja | ToolKind::ArmGcc)
    }
}

/// Where a discovered tool candidate path originated from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolPathSource {
    /// Explicitly configured by the user in `tools.toml` or the Settings UI.
    ConfiguredManual,
    /// Discovered in a directory listed on the `PATH` environment variable.
    PathEnv,
    /// Discovered in an extra user search directory.
    ExtraSearchDir,
    /// Discovered via Keil `TOOLS.INI` or Windows Registry.
    KeilToolsIni,
    /// Discovered in a standard Windows installation location (e.g. Program Files / WinGet / Toolchains).
    #[default]
    CommonInstallDir,
}

impl ToolPathSource {
    pub fn label(self) -> &'static str {
        match self {
            ToolPathSource::ConfiguredManual => crate::tr!("core.tools.source_manual"),
            ToolPathSource::PathEnv => "PATH",
            ToolPathSource::ExtraSearchDir => crate::tr!("core.tools.source_extra_dir"),
            ToolPathSource::KeilToolsIni => crate::tr!("core.tools.source_keil_ini"),
            ToolPathSource::CommonInstallDir => crate::tr!("core.tools.source_common_dir"),
        }
    }
}

/// Outcome of validating and running `--version` on a concrete tool path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolProbeStatus {
    /// Executable exists, ran cleanly (exit 0), and matched the expected tool's version signature.
    Available,
    /// No path configured and no candidate was discovered on this machine.
    Missing,
    /// Configured or candidate path does not exist on disk.
    NotFound { path: PathBuf },
    /// Path points to a directory rather than an executable file.
    NotAFile { path: PathBuf },
    /// Executable ran and produced output, but its identity does not match the expected `ToolKind`.
    WrongTool {
        path: PathBuf,
        expected: ToolKind,
        detected_summary: String,
    },
    /// Failed to spawn or returned a non-zero exit code.
    ExecutionFailed { path: PathBuf, detail: String },
    /// Version probe exceeded the configured wall-clock timeout and was terminated.
    TimedOut { path: PathBuf, timeout_ms: u64 },
    /// Probe was cancelled before completion.
    Cancelled,
}

impl ToolProbeStatus {
    pub fn is_available(&self) -> bool {
        matches!(self, ToolProbeStatus::Available)
    }

    pub fn is_missing(&self) -> bool {
        matches!(self, ToolProbeStatus::Missing)
    }

    pub fn is_error(&self) -> bool {
        matches!(
            self,
            ToolProbeStatus::NotFound { .. }
                | ToolProbeStatus::NotAFile { .. }
                | ToolProbeStatus::WrongTool { .. }
                | ToolProbeStatus::ExecutionFailed { .. }
                | ToolProbeStatus::TimedOut { .. }
        )
    }

    pub fn short_badge(&self) -> &'static str {
        match self {
            ToolProbeStatus::Available => crate::tr!("core.tools.badge_ready"),
            ToolProbeStatus::Missing => crate::tr!("core.tools.badge_missing"),
            ToolProbeStatus::NotFound { .. } => crate::tr!("core.tools.badge_not_found"),
            ToolProbeStatus::NotAFile { .. } => crate::tr!("core.tools.badge_not_a_file"),
            ToolProbeStatus::WrongTool { .. } => crate::tr!("core.tools.badge_wrong_tool"),
            ToolProbeStatus::ExecutionFailed { .. } => {
                crate::tr!("core.tools.badge_execution_failed")
            }
            ToolProbeStatus::TimedOut { .. } => crate::tr!("core.tools.badge_timed_out"),
            ToolProbeStatus::Cancelled => crate::tr!("core.tools.badge_cancelled"),
        }
    }

    pub fn detail_message(&self) -> String {
        match self {
            ToolProbeStatus::Available => crate::tr!("core.tools.detail_available").to_string(),
            ToolProbeStatus::Missing => crate::tr!("core.tools.detail_missing").to_string(),
            ToolProbeStatus::NotFound { path } => {
                crate::tr!("core.tools.detail_not_found", path = path.display())
            }
            ToolProbeStatus::NotAFile { path } => {
                crate::tr!("core.tools.detail_not_a_file", path = path.display())
            }
            ToolProbeStatus::WrongTool {
                path,
                expected,
                detected_summary,
            } => crate::tr!(
                "core.tools.detail_wrong_tool",
                path = path.display(),
                expected = expected.display_name(),
                output = detected_summary
            ),
            ToolProbeStatus::ExecutionFailed { path, detail } => crate::tr!(
                "core.tools.detail_execution_failed",
                path = path.display(),
                detail = detail
            ),
            ToolProbeStatus::TimedOut { path, timeout_ms } => crate::tr!(
                "core.tools.detail_timed_out",
                path = path.display(),
                timeout_ms = timeout_ms
            ),
            ToolProbeStatus::Cancelled => crate::tr!("core.tools.detail_cancelled").to_string(),
        }
    }
}

/// Probe result for a single concrete executable path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCandidate {
    pub kind: ToolKind,
    pub path: PathBuf,
    pub source: ToolPathSource,
    pub status: ToolProbeStatus,
    pub version: Option<String>,
    pub version_line: Option<String>,
    pub raw_output_preview: String,
    pub duration_ms: u64,
    /// Optional auxiliary discovery detail (e.g. OpenOCD scripts directory location).
    pub extra_note: Option<String>,
    /// Structured OpenOCD `-s <scripts_dir>` bound alongside this executable when `kind == OpenOcd`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scripts_dir: Option<PathBuf>,
}

/// Returns candidate OpenOCD `scripts` directories adjacent to `exe_path` in priority order.
pub fn candidate_openocd_scripts_dirs(exe_path: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let Some(bin_dir) = exe_path.parent() else {
        return dirs;
    };
    if let Some(root) = bin_dir.parent() {
        dirs.push(root.join("openocd").join("scripts"));
        dirs.push(root.join("share").join("openocd").join("scripts"));
        dirs.push(root.join("scripts"));
    }
    dirs.push(bin_dir.join("scripts"));
    dirs
}

/// Optional device programming/debug backends discovered alongside the 6 core embedded tools (§2.1 / §5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceBackendToolKind {
    Stm32CubeProgrammerCli,
    PyOcd,
}

impl DeviceBackendToolKind {
    pub const ALL: &'static [DeviceBackendToolKind] = &[
        DeviceBackendToolKind::Stm32CubeProgrammerCli,
        DeviceBackendToolKind::PyOcd,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            DeviceBackendToolKind::Stm32CubeProgrammerCli => "STM32_Programmer_CLI",
            DeviceBackendToolKind::PyOcd => "pyocd",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            DeviceBackendToolKind::Stm32CubeProgrammerCli => "STM32CubeProgrammer CLI",
            DeviceBackendToolKind::PyOcd => "pyOCD",
        }
    }

    pub const fn executable_name(self) -> &'static str {
        #[cfg(windows)]
        {
            match self {
                DeviceBackendToolKind::Stm32CubeProgrammerCli => "STM32_Programmer_CLI.exe",
                DeviceBackendToolKind::PyOcd => "pyocd.exe",
            }
        }
        #[cfg(not(windows))]
        {
            self.id()
        }
    }

    pub const fn version_args(self) -> &'static [&'static str] {
        &["--version"]
    }
}

/// Probe result for an optional device backend binary (`STM32_Programmer_CLI` or `pyocd`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceBackendToolCandidate {
    pub kind: DeviceBackendToolKind,
    pub executable: PathBuf,
    pub source: ToolPathSource,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Optional resource directory (e.g. `<CubeProgrammer>/bin/ExternalLoader` containing `.stldr` files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auxiliary_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_detail: Option<String>,
}

/// Recorded when a previously verified tool's version changed upon re-probing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolVersionDrift {
    pub previous_version: String,
    pub current_version: String,
}

/// Aggregated detection state for one `ToolKind` (active selection + all discovered versions).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDetectionEntry {
    pub kind: ToolKind,
    /// Explicit user path override if configured; `None` means auto-select best candidate.
    pub configured_path: Option<PathBuf>,
    /// Active effective candidate. When `configured_path` is `Some`, this reflects that exact
    /// configured path (including errors) instead of silently falling back to another binary.
    pub active: Option<ToolCandidate>,
    /// All discovered candidates (deduplicated) for multi-version inspection and switching.
    pub candidates: Vec<ToolCandidate>,
    /// Populated when the verified version changed compared to what was saved in `tools.toml`.
    pub version_drift: Option<ToolVersionDrift>,
}

impl ToolDetectionEntry {
    pub fn effective_status(&self) -> ToolProbeStatus {
        match &self.active {
            Some(candidate) => candidate.status.clone(),
            None => ToolProbeStatus::Missing,
        }
    }

    pub fn is_ready(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|c| c.status.is_available())
    }

    pub fn active_path(&self) -> Option<&Path> {
        self.active.as_ref().map(|c| c.path.as_path())
    }

    pub fn available_candidate_count(&self) -> usize {
        self.candidates
            .iter()
            .filter(|c| c.status.is_available())
            .count()
    }
}

/// High-level readiness counts for toolbar/status-bar badges.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ToolSummaryCounts {
    pub ready: usize,
    pub missing: usize,
    pub invalid: usize,
    pub build_core_ready: usize,
    pub build_core_total: usize,
    pub total: usize,
}

/// Complete snapshot returned by a background toolchain & local ecosystem probe run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolchainProbeReport {
    pub probe_epoch: u64,
    pub probed_unix_ms: u64,
    pub entries: BTreeMap<ToolKind, ToolDetectionEntry>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub device_backend_tools: BTreeMap<DeviceBackendToolKind, DeviceBackendToolCandidate>,
    /// Discovered and verified compiler suites (`ArmGnu`, `KeilAc6`, `KeilAc5`).
    #[serde(default)]
    pub compiler_profiles: Vec<CompilerProfileSpec>,
    /// Unified host tool detections (including `GnuMake`, `KeilUv4`, `CubeMX`, `CubeProgrammer`).
    #[serde(default)]
    pub host_tools: BTreeMap<HostToolKind, HostToolDetection>,
    /// Structured OpenOCD installation with matched `-s <scripts_dir>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openocd: Option<OpenOcdInstallation>,
    /// Read-only Keil MDK (`TOOLS.INI` / `UV4` / `AC5` / `AC6`) discovery snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keil_mdk: Option<KeilMdkInstallation>,
    /// Read-only ST official tools (`CubeMX`, `CubeProgrammer`, `ExternalLoader`, `SVD`) snapshot.
    #[serde(default)]
    pub st_ecosystem: StEcosystemReport,
    /// Level-1 lightweight CMSIS-Pack index across discovered Pack roots.
    #[serde(default)]
    pub cmsis_packs: CmsisPackIndex,
    /// Wall-clock duration (ms) of the read-only Keil/ST/CMSIS-Pack ecosystem scan.
    #[serde(default)]
    pub ecosystem_scan_duration_ms: u64,
}

impl ToolchainProbeReport {
    pub fn new(probe_epoch: u64, probed_unix_ms: u64) -> Self {
        Self {
            probe_epoch,
            probed_unix_ms,
            entries: BTreeMap::new(),
            device_backend_tools: BTreeMap::new(),
            compiler_profiles: Vec::new(),
            host_tools: BTreeMap::new(),
            openocd: None,
            keil_mdk: None,
            st_ecosystem: StEcosystemReport::default(),
            cmsis_packs: CmsisPackIndex::empty(),
            ecosystem_scan_duration_ms: 0,
        }
    }

    pub fn entry(&self, kind: ToolKind) -> Option<&ToolDetectionEntry> {
        self.entries.get(&kind)
    }

    /// Returns the verified executable path for `kind` if and only if its active candidate is ready.
    /// Designed to be consumed directly by M2 `B-01` (CMake preset & File API).
    pub fn ready_tool_path(&self, kind: ToolKind) -> Option<&Path> {
        let entry = self.entries.get(&kind)?;
        let active = entry.active.as_ref()?;
        active
            .status
            .is_available()
            .then_some(active.path.as_path())
    }

    pub fn ready_host_tool_path(&self, kind: HostToolKind) -> Option<&Path> {
        if let Some(entry) = self.host_tools.get(&kind)
            && entry.available
            && let Some(path) = entry.path.as_deref()
        {
            return Some(path);
        }
        kind.to_tool_kind().and_then(|tk| self.ready_tool_path(tk))
    }

    pub fn openocd_installation(&self) -> Option<OpenOcdInstallation> {
        if let Some(inst) = &self.openocd {
            return Some(inst.clone());
        }
        let active = self.entries.get(&ToolKind::OpenOcd)?.active.as_ref()?;
        if !active.status.is_available() {
            return None;
        }
        Some(OpenOcdInstallation {
            executable: active.path.clone(),
            scripts_dir: active.scripts_dir.clone(),
            target_scripts: Vec::new(),
            version: active.version.clone().unwrap_or_default(),
        })
    }

    pub fn profiles_for_family(&self, family: CompilerFamily) -> Vec<&CompilerProfileSpec> {
        self.compiler_profiles
            .iter()
            .filter(|p| p.family == family)
            .collect()
    }

    pub fn find_profile(&self, profile_id: &str) -> Option<&CompilerProfileSpec> {
        self.compiler_profiles
            .iter()
            .find(|p| p.profile_id.eq_ignore_ascii_case(profile_id.trim()))
    }

    pub fn ready_openocd(&self) -> Option<OpenOcdInstallation> {
        self.openocd_installation().filter(|inst| {
            inst.scripts_dir
                .as_ref()
                .is_some_and(|d| !d.as_os_str().is_empty())
        })
    }

    pub fn has_openocd_without_scripts(&self) -> bool {
        self.openocd_installation().is_some() && self.ready_openocd().is_none()
    }

    /// Returns the verified optional device backend (`STM32_Programmer_CLI` or `pyOCD`) if ready.
    pub fn ready_device_backend_tool(
        &self,
        kind: DeviceBackendToolKind,
    ) -> Option<&DeviceBackendToolCandidate> {
        self.device_backend_tools.get(&kind).filter(|c| c.available)
    }

    pub fn summary_counts(&self) -> ToolSummaryCounts {
        let mut counts = ToolSummaryCounts {
            total: ToolKind::ALL.len(),
            build_core_total: ToolKind::ALL
                .iter()
                .filter(|k| k.is_required_for_build())
                .count(),
            ..ToolSummaryCounts::default()
        };

        for &kind in ToolKind::ALL {
            match self.entries.get(&kind).map(|e| e.effective_status()) {
                Some(ToolProbeStatus::Available) => {
                    counts.ready += 1;
                    if kind.is_required_for_build() {
                        counts.build_core_ready += 1;
                    }
                }
                Some(ToolProbeStatus::Missing) | None => {
                    counts.missing += 1;
                }
                Some(ToolProbeStatus::Cancelled) => {
                    counts.missing += 1;
                }
                Some(_) => {
                    counts.invalid += 1;
                }
            }
        }

        counts
    }

    pub fn has_version_drift(&self) -> bool {
        self.entries.values().any(|e| e.version_drift.is_some())
    }
}

/// Per-tool user override stored in user-level `tools.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserToolOverride {
    /// Explicit absolute executable path chosen by the user. `None` means auto-discover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// Optional explicit OpenOCD `-s <scripts_dir>` override when `kind == OpenOcd`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scripts_dir: Option<PathBuf>,
    /// Optional explicit CubeProgrammer `ExternalLoader` directory override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_loaders_dir: Option<PathBuf>,
    /// Last verified version string recorded when the user saved settings (for drift detection).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verified_version: Option<String>,
    /// Last verified raw first version line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verified_line: Option<String>,
}

impl UserToolOverride {
    pub fn is_empty(&self) -> bool {
        self.path.is_none()
            && self.scripts_dir.is_none()
            && self.external_loaders_dir.is_none()
            && self.last_verified_version.is_none()
            && self.last_verified_line.is_none()
    }
}

/// Versioned user-level toolchain configuration persisted in `%APPDATA%\Pinara\config\tools.toml`.
///
/// Upgraded to `USER_TOOLS_SCHEMA_VERSION = 2` in v0.2 (`T2-01`) with lossless v1 migration.
/// Local machine paths are NEVER written into shared project `.pinara/project.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserToolsConfig {
    pub schema_version: u32,
    /// Local EIM installation ID. An absent selection follows the active environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub esp_idf_installation: Option<String>,
    /// Optional explicit local `STM32CubeMX.exe` path override (`None` = auto-discover).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cubemx_path: Option<PathBuf>,
    #[serde(default = "default_probe_timeout_secs")]
    pub probe_timeout_secs: u64,
    #[serde(default)]
    pub extra_search_dirs: Vec<PathBuf>,
    /// Core 6-tool overrides preserved for full backward compatibility with v1 & UI inputs.
    #[serde(default)]
    pub tools: BTreeMap<ToolKind, UserToolOverride>,
    /// Extended host tool overrides (`GnuMake`, `KeilUv4`, `Stm32CubeMx`, `Stm32CubeProgrammerCli`, etc.).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub host_tools: BTreeMap<HostToolKind, UserToolOverride>,
    /// Explicit user-configured Keil MDK root directory (e.g. `D:\Keil_v5`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keil_mdk_root: Option<PathBuf>,
    /// Explicit user-configured ST installation roots / search directories.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub st_search_dirs: Vec<PathBuf>,
    /// Explicit user-configured CMSIS-Pack root directories (highest priority in `T2-02`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cmsis_pack_roots: Vec<PathBuf>,
    /// User-added compiler roots or compiler executables for multi-version profile discovery.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub manual_compiler_paths: Vec<PathBuf>,
    /// User-level preferred default `profile_id` per `CompilerFamily`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub default_profiles: BTreeMap<CompilerFamily, String>,
}

const fn default_probe_timeout_secs() -> u64 {
    DEFAULT_TOOL_PROBE_TIMEOUT_SECS
}

impl Default for UserToolsConfig {
    fn default() -> Self {
        Self {
            schema_version: USER_TOOLS_SCHEMA_VERSION,
            esp_idf_installation: None,
            cubemx_path: None,
            probe_timeout_secs: DEFAULT_TOOL_PROBE_TIMEOUT_SECS,
            extra_search_dirs: Vec::new(),
            tools: BTreeMap::new(),
            host_tools: BTreeMap::new(),
            keil_mdk_root: None,
            st_search_dirs: Vec::new(),
            cmsis_pack_roots: Vec::new(),
            manual_compiler_paths: Vec::new(),
            default_profiles: BTreeMap::new(),
        }
    }
}

impl UserToolsConfig {
    pub fn validate(&self) -> Result<(), PinaraError> {
        if self.schema_version != USER_TOOLS_SCHEMA_VERSION {
            return Err(PinaraError::UnsupportedSchemaVersion {
                kind: crate::tr!("core.tools.schema_tools_config").to_string(),
                found: self.schema_version,
                supported: USER_TOOLS_SCHEMA_VERSION,
            });
        }
        Ok(())
    }

    /// Migrates a loaded `schema_version = 1` configuration in-memory to `schema_version = 2`
    /// without losing any configured tool paths, extra search directories, or verified versions.
    pub fn migrate_if_needed(&mut self) -> Result<Option<u32>, PinaraError> {
        if self.schema_version == LEGACY_USER_TOOLS_SCHEMA_VERSION_V1 {
            let from = self.schema_version;
            self.schema_version = USER_TOOLS_SCHEMA_VERSION;

            // Mirror v1 non-compiler tools into `host_tools` and v1 `arm-none-eabi-gcc` into `manual_compiler_paths`.
            for (&kind, ov) in &self.tools {
                if let Some(host_kind) = HostToolKind::from_tool_kind(kind) {
                    self.host_tools
                        .entry(host_kind)
                        .or_insert_with(|| ov.clone());
                } else if kind == ToolKind::ArmGcc
                    && let Some(gcc_path) = ov.path.as_ref().filter(|p| !p.as_os_str().is_empty())
                {
                    let key = FilePathKey::from_path(gcc_path);
                    if !self
                        .manual_compiler_paths
                        .iter()
                        .any(|existing| FilePathKey::from_path(existing) == key)
                    {
                        self.manual_compiler_paths.push(gcc_path.clone());
                    }
                }
            }
            return Ok(Some(from));
        }

        self.validate()?;
        if let Some(mx_path) = self
            .cubemx_path
            .clone()
            .filter(|p| !p.as_os_str().is_empty())
        {
            let entry = self
                .host_tools
                .entry(HostToolKind::Stm32CubeMx)
                .or_default();
            if entry.path.is_none() {
                entry.path = Some(mx_path);
            }
        }
        // Keep shared `tools` and `host_tools` synchronized when loaded from v2.
        for (&host_kind, ov) in &self.host_tools {
            if let Some(core_kind) = host_kind.to_tool_kind() {
                self.tools.entry(core_kind).or_insert_with(|| ov.clone());
            }
        }
        Ok(None)
    }

    pub fn effective_timeout_secs(&self) -> u64 {
        self.probe_timeout_secs
            .clamp(MIN_TOOL_PROBE_TIMEOUT_SECS, MAX_TOOL_PROBE_TIMEOUT_SECS)
    }

    pub fn configured_path(&self, kind: ToolKind) -> Option<&Path> {
        self.tools
            .get(&kind)
            .and_then(|entry| entry.path.as_deref())
            .or_else(|| {
                HostToolKind::from_tool_kind(kind).and_then(|hk| {
                    self.host_tools
                        .get(&hk)
                        .and_then(|entry| entry.path.as_deref())
                })
            })
            .filter(|p| !p.as_os_str().is_empty())
    }

    pub fn configured_host_tool_path(&self, kind: HostToolKind) -> Option<&Path> {
        self.host_tools
            .get(&kind)
            .and_then(|entry| entry.path.as_deref())
            .or_else(|| {
                kind.to_tool_kind()
                    .and_then(|tk| self.tools.get(&tk).and_then(|entry| entry.path.as_deref()))
            })
            .or_else(|| {
                (kind == HostToolKind::Stm32CubeMx)
                    .then_some(self.cubemx_path.as_deref())
                    .flatten()
            })
            .filter(|p| !p.as_os_str().is_empty())
    }

    pub fn last_verified_version(&self, kind: ToolKind) -> Option<&str> {
        self.tools
            .get(&kind)
            .and_then(|entry| entry.last_verified_version.as_deref())
            .filter(|v| !v.is_empty())
    }

    pub fn set_tool_path(&mut self, kind: ToolKind, path: Option<PathBuf>) {
        let normalized = normalize_optional_path(path);

        let entry = self.tools.entry(kind).or_default();
        if entry.path != normalized {
            entry.path = normalized.clone();
            // Clear stale verified version when switching to a different path until re-verified
            entry.last_verified_version = None;
            entry.last_verified_line = None;
        }
        if entry.is_empty() {
            self.tools.remove(&kind);
        }

        if let Some(host_kind) = HostToolKind::from_tool_kind(kind) {
            let host_entry = self.host_tools.entry(host_kind).or_default();
            if host_entry.path != normalized {
                host_entry.path = normalized;
                host_entry.last_verified_version = None;
                host_entry.last_verified_line = None;
            }
            if host_entry.is_empty() {
                self.host_tools.remove(&host_kind);
            }
        }
    }

    pub fn set_host_tool_path(&mut self, kind: HostToolKind, path: Option<PathBuf>) {
        if let Some(core_kind) = kind.to_tool_kind() {
            self.set_tool_path(core_kind, path);
            return;
        }
        let normalized = normalize_optional_path(path);
        if kind == HostToolKind::Stm32CubeMx {
            self.cubemx_path = normalized.clone();
        }
        let entry = self.host_tools.entry(kind).or_default();
        if entry.path != normalized {
            entry.path = normalized;
            entry.last_verified_version = None;
            entry.last_verified_line = None;
        }
        if entry.is_empty() {
            self.host_tools.remove(&kind);
        }
    }

    pub fn record_verified_version(
        &mut self,
        kind: ToolKind,
        version: Option<String>,
        version_line: Option<String>,
    ) {
        let entry = self.tools.entry(kind).or_default();
        entry.last_verified_version = version.clone();
        entry.last_verified_line = version_line.clone();
        if entry.is_empty() {
            self.tools.remove(&kind);
        }

        if let Some(host_kind) = HostToolKind::from_tool_kind(kind) {
            let host_entry = self.host_tools.entry(host_kind).or_default();
            host_entry.last_verified_version = version;
            host_entry.last_verified_line = version_line;
            if host_entry.is_empty() {
                self.host_tools.remove(&host_kind);
            }
        }
    }
}

fn normalize_optional_path(path: Option<PathBuf>) -> Option<PathBuf> {
    path.and_then(|p| {
        let trimmed = p.to_string_lossy().trim().to_string();
        if trimmed.is_empty() {
            None
        } else {
            Some(PathBuf::from(trimmed))
        }
    })
}

/// Pure parsing result of a tool's `--version` combined output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolVersionParseResult {
    Matched {
        version: String,
        version_line: String,
    },
    IdentityMismatch {
        first_line: String,
    },
}

/// Parses and validates tool identity & version from combined stdout/stderr output.
///
/// Rejects wrong binaries even if they exit 0 (e.g. pointing `cmake` at `ninja.exe` or `cmd.exe`).
pub fn parse_tool_version(kind: ToolKind, combined_output: &str) -> ToolVersionParseResult {
    let lines: Vec<&str> = combined_output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();

    let Some(&first_line) = lines.first() else {
        return ToolVersionParseResult::IdentityMismatch {
            first_line: crate::tr!("core.tools.no_output").to_string(),
        };
    };

    match kind {
        ToolKind::Cmake => {
            for &line in &lines {
                let lower = line.to_ascii_lowercase();
                if let Some(pos) = lower.find("cmake version ") {
                    let after = &line[pos + "cmake version ".len()..];
                    if let Some(ver) = first_version_token(after) {
                        return ToolVersionParseResult::Matched {
                            version: ver,
                            version_line: line.to_string(),
                        };
                    }
                }
            }
            ToolVersionParseResult::IdentityMismatch {
                first_line: first_line.to_string(),
            }
        }
        ToolKind::Ninja => {
            let lower = first_line.to_ascii_lowercase();
            let looks_like_other_tool = [
                "cmake",
                "gcc",
                "gdb",
                "clang",
                "openocd",
                "on-chip",
                "microsoft",
                "powershell",
                "usage:",
            ]
            .iter()
            .any(|kw| lower.contains(kw));
            let single_token = !first_line.chars().any(char::is_whitespace);
            if !looks_like_other_tool
                && single_token
                && is_plausible_version_token(first_line)
                && lines.len() <= 2
            {
                return ToolVersionParseResult::Matched {
                    version: first_line.to_string(),
                    version_line: first_line.to_string(),
                };
            }
            ToolVersionParseResult::IdentityMismatch {
                first_line: first_line.to_string(),
            }
        }
        ToolKind::ArmGcc => {
            for &line in &lines {
                let lower = line.to_ascii_lowercase();
                if lower.contains("arm-none-eabi")
                    && lower.contains("gcc")
                    && !lower.contains("gdb")
                    && let Some(ver) = extract_gnu_version(line)
                {
                    return ToolVersionParseResult::Matched {
                        version: ver,
                        version_line: line.to_string(),
                    };
                }
            }
            ToolVersionParseResult::IdentityMismatch {
                first_line: first_line.to_string(),
            }
        }
        ToolKind::ArmGdb => {
            for &line in &lines {
                let lower = line.to_ascii_lowercase();
                if lower.contains("gnu gdb")
                    && !lower.contains("arm-none-eabi-gcc")
                    && let Some(ver) = extract_gnu_version(line)
                {
                    return ToolVersionParseResult::Matched {
                        version: ver,
                        version_line: line.to_string(),
                    };
                }
            }
            ToolVersionParseResult::IdentityMismatch {
                first_line: first_line.to_string(),
            }
        }
        ToolKind::Clangd => {
            for &line in &lines {
                let lower = line.to_ascii_lowercase();
                if let Some(pos) = lower.find("clangd version ") {
                    let after = &line[pos + "clangd version ".len()..];
                    if let Some(ver) = first_version_token(after) {
                        return ToolVersionParseResult::Matched {
                            version: ver,
                            version_line: line.to_string(),
                        };
                    }
                }
            }
            ToolVersionParseResult::IdentityMismatch {
                first_line: first_line.to_string(),
            }
        }
        ToolKind::OpenOcd => {
            for &line in &lines {
                let lower = line.to_ascii_lowercase();
                if let Some(pos) = lower.find("open on-chip debugger ") {
                    let after = &line[pos + "open on-chip debugger ".len()..];
                    if let Some(ver) = first_version_token(after) {
                        return ToolVersionParseResult::Matched {
                            version: ver,
                            version_line: line.to_string(),
                        };
                    }
                }
            }
            ToolVersionParseResult::IdentityMismatch {
                first_line: first_line.to_string(),
            }
        }
    }
}

/// Parses `--version` output for optional device backend tools (`STM32_Programmer_CLI` and `pyocd`).
pub fn parse_device_backend_tool_version(
    kind: DeviceBackendToolKind,
    combined_output: &str,
) -> ToolVersionParseResult {
    let lines: Vec<&str> = combined_output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let Some(&first_line) = lines.first() else {
        return ToolVersionParseResult::IdentityMismatch {
            first_line: crate::tr!("core.tools.no_output").to_string(),
        };
    };

    match kind {
        DeviceBackendToolKind::Stm32CubeProgrammerCli => {
            for &line in &lines {
                let lower = line.to_ascii_lowercase();
                if let Some(pos) = lower.find("stm32cubeprogrammer version:") {
                    let after = line[pos + "stm32cubeprogrammer version:".len()..].trim();
                    if let Some(ver) = first_version_token(after) {
                        return ToolVersionParseResult::Matched {
                            version: ver,
                            version_line: line.to_string(),
                        };
                    }
                }
                if let Some(pos) = lower.find("stm32cubeprogrammer v") {
                    let after = line[pos + "stm32cubeprogrammer v".len()..].trim();
                    if let Some(ver) = first_version_token(after) {
                        return ToolVersionParseResult::Matched {
                            version: ver,
                            version_line: line.to_string(),
                        };
                    }
                }
            }
            ToolVersionParseResult::IdentityMismatch {
                first_line: first_line.to_string(),
            }
        }
        DeviceBackendToolKind::PyOcd => {
            let lower = first_line.to_ascii_lowercase();
            let looks_like_other_tool = [
                "cmake",
                "gcc",
                "gdb",
                "clang",
                "openocd",
                "stm32cubeprogrammer",
                "microsoft",
                "powershell",
            ]
            .iter()
            .any(|kw| lower.contains(kw));
            if !looks_like_other_tool {
                if let Some(after) = lower.strip_prefix("pyocd ")
                    && let Some(ver) = first_version_token(after)
                {
                    return ToolVersionParseResult::Matched {
                        version: ver,
                        version_line: first_line.to_string(),
                    };
                }
                if !first_line.chars().any(char::is_whitespace)
                    && is_plausible_version_token(first_line)
                    && lines.len() <= 3
                {
                    return ToolVersionParseResult::Matched {
                        version: first_line.to_string(),
                        version_line: first_line.to_string(),
                    };
                }
            }
            ToolVersionParseResult::IdentityMismatch {
                first_line: first_line.to_string(),
            }
        }
    }
}

/// Checks whether a newly verified version differs from a previously saved verified version.
pub fn compute_version_drift(
    saved_version: Option<&str>,
    current_version: Option<&str>,
) -> Option<ToolVersionDrift> {
    let prev = saved_version?.trim();
    let curr = current_version?.trim();
    if prev.is_empty() || curr.is_empty() || prev == curr {
        return None;
    }
    Some(ToolVersionDrift {
        previous_version: prev.to_string(),
        current_version: curr.to_string(),
    })
}

fn first_version_token(text: &str) -> Option<String> {
    let token = text
        .split_whitespace()
        .next()?
        .trim_end_matches([',', ';', ')']);
    is_plausible_version_token(token).then(|| token.to_string())
}

fn extract_gnu_version(line: &str) -> Option<String> {
    // Typical GNU format: `arm-none-eabi-gcc.exe (Arm GNU Toolchain 15.3.Rel1 (Build arm-15.149)) 15.3.1 20260627`
    // or `GNU gdb (Arm GNU Toolchain 15.3.Rel1 (Build arm-15.149)) 16.3.90.20250906-git`
    if let Some(idx) = line.rfind(')') {
        let tail = line[idx + 1..].trim();
        if let Some(ver) = first_version_token(tail) {
            return Some(ver);
        }
    }
    // Fallback: scan tokens right-to-left or left-to-right for `X.Y` numeric version
    for token in line.split_whitespace() {
        let cleaned = token.trim_matches(|c: char| c == '(' || c == ')' || c == ',');
        if is_plausible_version_token(cleaned) {
            return Some(cleaned.to_string());
        }
    }
    None
}

fn is_plausible_version_token(token: &str) -> bool {
    let mut chars = token.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_digit() {
        return false;
    }
    if !token.contains('.') {
        return false;
    }
    token
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_baseline_version_outputs_for_all_six_tools() {
        assert_eq!(
            parse_tool_version(
                ToolKind::Cmake,
                "cmake version 4.4.2\nCMake suite maintained and supported by Kitware."
            ),
            ToolVersionParseResult::Matched {
                version: "4.4.2".into(),
                version_line: "cmake version 4.4.2".into(),
            }
        );

        assert_eq!(
            parse_tool_version(ToolKind::Ninja, "1.13.2\r\n"),
            ToolVersionParseResult::Matched {
                version: "1.13.2".into(),
                version_line: "1.13.2".into(),
            }
        );

        assert_eq!(
            parse_tool_version(
                ToolKind::ArmGcc,
                "arm-none-eabi-gcc.exe (Arm GNU Toolchain 15.3.Rel1 (Build arm-15.149)) 15.3.1 20260627\nCopyright (C) 2025"
            ),
            ToolVersionParseResult::Matched {
                version: "15.3.1".into(),
                version_line:
                    "arm-none-eabi-gcc.exe (Arm GNU Toolchain 15.3.Rel1 (Build arm-15.149)) 15.3.1 20260627"
                        .into(),
            }
        );

        assert_eq!(
            parse_tool_version(
                ToolKind::ArmGdb,
                "GNU gdb (Arm GNU Toolchain 15.3.Rel1 (Build arm-15.149)) 16.3.90.20250906-git\nCopyright"
            ),
            ToolVersionParseResult::Matched {
                version: "16.3.90.20250906-git".into(),
                version_line:
                    "GNU gdb (Arm GNU Toolchain 15.3.Rel1 (Build arm-15.149)) 16.3.90.20250906-git"
                        .into(),
            }
        );

        assert_eq!(
            parse_tool_version(
                ToolKind::Clangd,
                "clangd version 19.1.7 (https://github.com/llvm/llvm-project)\nFeatures: windows"
            ),
            ToolVersionParseResult::Matched {
                version: "19.1.7".into(),
                version_line: "clangd version 19.1.7 (https://github.com/llvm/llvm-project)".into(),
            }
        );

        assert_eq!(
            parse_tool_version(
                ToolKind::OpenOcd,
                "xPack Open On-Chip Debugger 0.12.0+dev-02228-ge5888bda3-dirty (2025-10-04-22:44)\nLicensed under GNU GPL v2"
            ),
            ToolVersionParseResult::Matched {
                version: "0.12.0+dev-02228-ge5888bda3-dirty".into(),
                version_line:
                    "xPack Open On-Chip Debugger 0.12.0+dev-02228-ge5888bda3-dirty (2025-10-04-22:44)"
                        .into(),
            }
        );
    }

    #[test]
    fn rejects_wrong_tool_outputs_even_when_exit_zero() {
        // Pointing cmake at ninja.exe
        assert!(matches!(
            parse_tool_version(ToolKind::Cmake, "1.13.2\n"),
            ToolVersionParseResult::IdentityMismatch { .. }
        ));
        // Pointing ninja at cmake.exe
        assert!(matches!(
            parse_tool_version(ToolKind::Ninja, "cmake version 4.4.2\n"),
            ToolVersionParseResult::IdentityMismatch { .. }
        ));
        // Pointing arm-none-eabi-gcc at arm-none-eabi-gdb or host gcc
        assert!(matches!(
            parse_tool_version(
                ToolKind::ArmGcc,
                "GNU gdb (Arm GNU Toolchain 15.3.Rel1) 16.3.90\n"
            ),
            ToolVersionParseResult::IdentityMismatch { .. }
        ));
        assert!(matches!(
            parse_tool_version(ToolKind::ArmGcc, "gcc (MinGW-W64) 14.2.0\n"),
            ToolVersionParseResult::IdentityMismatch { .. }
        ));
        // Pointing clangd at empty output or cmd.exe banner
        assert!(matches!(
            parse_tool_version(ToolKind::Clangd, "Microsoft Windows [Version 10.0.26200]"),
            ToolVersionParseResult::IdentityMismatch { .. }
        ));
        assert!(matches!(
            parse_tool_version(ToolKind::OpenOcd, "   \n  "),
            ToolVersionParseResult::IdentityMismatch { .. }
        ));
    }

    #[test]
    fn config_rejects_unknown_schema_version_and_tracks_version_drift() {
        let mut cfg = UserToolsConfig::default();
        assert!(cfg.validate().is_ok());

        cfg.schema_version = USER_TOOLS_SCHEMA_VERSION + 3;
        let err = cfg.validate().unwrap_err();
        assert!(matches!(
            err,
            PinaraError::UnsupportedSchemaVersion {
                found: 5,
                supported: 2,
                ..
            }
        ));

        assert_eq!(compute_version_drift(Some("4.4.2"), Some("4.4.2")), None);
        assert_eq!(
            compute_version_drift(Some("3.31.0"), Some("4.4.2")),
            Some(ToolVersionDrift {
                previous_version: "3.31.0".into(),
                current_version: "4.4.2".into(),
            })
        );
    }

    #[test]
    fn parses_cube_programmer_and_pyocd_versions_and_openocd_script_candidates() {
        let cube_banner = "\
      -------------------------------------------------------------------
                       STM32CubeProgrammer v2.21.0
      -------------------------------------------------------------------
STM32CubeProgrammer version: 2.21.0";
        assert_eq!(
            parse_device_backend_tool_version(
                DeviceBackendToolKind::Stm32CubeProgrammerCli,
                cube_banner
            ),
            ToolVersionParseResult::Matched {
                version: "2.21.0".into(),
                version_line: "STM32CubeProgrammer v2.21.0".into(),
            }
        );
        assert_eq!(
            parse_device_backend_tool_version(DeviceBackendToolKind::PyOcd, "0.36.0\n"),
            ToolVersionParseResult::Matched {
                version: "0.36.0".into(),
                version_line: "0.36.0".into(),
            }
        );
        assert!(matches!(
            parse_device_backend_tool_version(
                DeviceBackendToolKind::Stm32CubeProgrammerCli,
                "cmake version 4.4.2"
            ),
            ToolVersionParseResult::IdentityMismatch { .. }
        ));

        let candidates =
            candidate_openocd_scripts_dirs(Path::new(r"C:\xpack-openocd-0.12.0-7\bin\openocd.exe"));
        assert_eq!(
            candidates[0],
            PathBuf::from(r"C:\xpack-openocd-0.12.0-7\openocd\scripts")
        );
    }

    #[test]
    fn migrates_v1_tools_config_to_v2_losslessly() {
        let v1_json = serde_json::json!({
            "schema_version": 1,
            "probe_timeout_secs": 9,
            "extra_search_dirs": [r"E:\Toolchains"],
            "tools": {
                "cmake": {
                    "path": r"C:\Program Files\CMake\bin\cmake.exe",
                    "last_verified_version": "4.4.2",
                    "last_verified_line": "cmake version 4.4.2"
                },
                "arm-none-eabi-gcc": {
                    "path": r"D:\ArmGnu\14.2\bin\arm-none-eabi-gcc.exe",
                    "last_verified_version": "14.2.1"
                }
            }
        });

        let mut parsed: UserToolsConfig =
            serde_json::from_value(v1_json).expect("parse v1 UserToolsConfig");
        let migrated_from = parsed.migrate_if_needed().expect("migrate v1 -> v2");
        assert_eq!(migrated_from, Some(1));
        assert_eq!(parsed.schema_version, USER_TOOLS_SCHEMA_VERSION);
        assert_eq!(parsed.probe_timeout_secs, 9);
        assert_eq!(
            parsed.configured_path(ToolKind::Cmake),
            Some(Path::new(r"C:\Program Files\CMake\bin\cmake.exe"))
        );
        assert_eq!(
            parsed.configured_host_tool_path(HostToolKind::Cmake),
            Some(Path::new(r"C:\Program Files\CMake\bin\cmake.exe"))
        );
        assert_eq!(
            parsed.configured_path(ToolKind::ArmGcc),
            Some(Path::new(r"D:\ArmGnu\14.2\bin\arm-none-eabi-gcc.exe"))
        );
        assert_eq!(
            parsed.manual_compiler_paths,
            vec![PathBuf::from(r"D:\ArmGnu\14.2\bin\arm-none-eabi-gcc.exe")]
        );
        assert!(parsed.validate().is_ok());
    }
}
