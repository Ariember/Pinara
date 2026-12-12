use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::document::sha256_hex;
use crate::error::PinaraError;
use crate::packs::CmsisPackIndex;
use crate::tools::{ToolKind, ToolPathSource, ToolVersionParseResult, parse_tool_version};
use crate::workspace::{FilePathKey, strip_windows_verbatim_prefix};

pub use crate::project::{LOCAL_PROJECT_CONFIG_SCHEMA_VERSION, LocalProjectConfig};

/// Compiler suite family managed by Pinara v0.2 (`T2-01`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CompilerFamily {
    #[serde(alias = "gnu-arm", alias = "arm_gnu", alias = "gnu_arm")]
    ArmGnu,
    #[serde(alias = "keil_ac6", alias = "ac6")]
    KeilAc6,
    #[serde(alias = "keil_ac5", alias = "ac5")]
    KeilAc5,
    #[serde(alias = "esp-idf", alias = "esp_idf_managed")]
    EspIdfManaged,
}

impl CompilerFamily {
    pub const ALL: &'static [CompilerFamily] = &[
        CompilerFamily::ArmGnu,
        CompilerFamily::KeilAc6,
        CompilerFamily::KeilAc5,
        CompilerFamily::EspIdfManaged,
    ];

    pub const NATIVE_FAMILIES: &'static [CompilerFamily] = &[
        CompilerFamily::ArmGnu,
        CompilerFamily::KeilAc6,
        CompilerFamily::KeilAc5,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            CompilerFamily::ArmGnu => "arm-gnu",
            CompilerFamily::KeilAc6 => "keil-ac6",
            CompilerFamily::KeilAc5 => "keil-ac5",
            CompilerFamily::EspIdfManaged => "esp-idf-managed",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            CompilerFamily::ArmGnu => crate::tr!("core.tools.family_arm_gnu"),
            CompilerFamily::KeilAc6 => crate::tr!("core.tools.family_keil_ac6"),
            CompilerFamily::KeilAc5 => crate::tr!("core.tools.family_keil_ac5"),
            CompilerFamily::EspIdfManaged => crate::tr!("core.tools.family_esp_idf"),
        }
    }

    pub const fn short_badge(self) -> &'static str {
        match self {
            CompilerFamily::ArmGnu => "Arm GNU",
            CompilerFamily::KeilAc6 => "Keil AC6",
            CompilerFamily::KeilAc5 => "Keil AC5",
            CompilerFamily::EspIdfManaged => "ESP-IDF",
        }
    }

    pub const fn is_keil(self) -> bool {
        matches!(self, CompilerFamily::KeilAc6 | CompilerFamily::KeilAc5)
    }

    pub const fn is_gnu(self) -> bool {
        matches!(self, CompilerFamily::ArmGnu)
    }

    pub fn build_profile_id(self, version: &str) -> String {
        let slug = sanitize_profile_slug(version);
        if slug.is_empty() {
            format!("{}-unknown", self.id())
        } else {
            format!("{}-{slug}", self.id())
        }
    }

    /// Generates a stable machine-local profile ID bound to the canonical installation path
    /// (`<family>-<version>-<8hex_path_hash>`), preventing `PATH` reordering or removal of a
    /// sibling same-version installation from shifting saved Target bindings (`T2-01`).
    pub fn build_local_profile_id(self, version: &str, compiler_c: &Path) -> String {
        let base = self.build_profile_id(version);
        let clean = strip_windows_verbatim_prefix(compiler_c);
        let canonical = std::fs::canonicalize(&clean).unwrap_or(clean);
        let key = FilePathKey::from_path(&canonical);
        let digest = sha256_hex(key.as_str().as_bytes());
        let short_hash = &digest[..8];
        format!("{base}-{short_hash}")
    }
}

/// Complete specification of a discovered & verified local compiler suite (`T2-01`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompilerProfileSpec {
    /// Deterministic local profile identifier (e.g. `"arm-gnu-15.3.1"`, `"keil-ac6-6.22"`).
    pub profile_id: String,
    pub family: CompilerFamily,
    pub root_dir: PathBuf,
    pub compiler_c: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compiler_cxx: Option<PathBuf>,
    pub assembler: PathBuf,
    pub linker: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objcopy_or_fromelf: Option<PathBuf>,
    pub detected_version: String,
    pub raw_version_line: String,
    #[serde(default)]
    pub system_include_dirs: Vec<PathBuf>,
    #[serde(default = "default_profile_source")]
    pub source: ToolPathSource,
}

const fn default_profile_source() -> ToolPathSource {
    ToolPathSource::CommonInstallDir
}

impl CompilerProfileSpec {
    pub fn bin_dir(&self) -> Option<&Path> {
        self.compiler_c.parent()
    }

    pub fn summary_label(&self) -> String {
        if self.detected_version.trim().is_empty() {
            self.family.short_badge().to_string()
        } else {
            format!("{} {}", self.family.short_badge(), self.detected_version)
        }
    }

    pub fn matches_version_prefix(&self, prefix: &str) -> bool {
        let clean = prefix.trim().trim_start_matches(['v', 'V']);
        if clean.is_empty() {
            return true;
        }
        let ver = self.detected_version.trim().trim_start_matches(['v', 'V']);
        if ver.eq_ignore_ascii_case(clean) {
            return true;
        }
        ver.to_ascii_lowercase()
            .strip_prefix(&clean.to_ascii_lowercase())
            .is_some_and(|rest| {
                rest.is_empty()
                    || rest.starts_with('.')
                    || rest.starts_with('u')
                    || rest.starts_with('-')
                    || rest.starts_with('+')
            })
    }

    /// Computes `__ARMCC_VERSION` integer macro value for Keil AC5 (`5MMbbbb`) or AC6 (`6MM00bb`)
    /// so `L2-01` derived `compile_commands.json` can inject accurate dialect macros.
    pub fn armcc_version_macro_value(&self) -> Option<u32> {
        match self.family {
            CompilerFamily::KeilAc5 => {
                // e.g. "5.06u7" -> major=5, minor=06, build_or_upd
                let ver = self.detected_version.trim();
                let (maj_min, _upd) = ver.split_once('u').unwrap_or((ver, "0"));
                let mut it = maj_min.split('.');
                let major: u32 = it.next()?.parse().ok()?;
                let minor: u32 = it.next().unwrap_or("0").parse().ok()?;
                // Extract `(build NNN)` from raw_version_line when available.
                let build = extract_parenthesized_build_number(&self.raw_version_line).unwrap_or(0);
                Some(major * 1_000_000 + minor * 10_000 + build.min(9999))
            }
            CompilerFamily::KeilAc6 => {
                let mut it = self.detected_version.trim().split('.');
                let major: u32 = it.next()?.parse().ok()?;
                let minor: u32 = it.next().unwrap_or("0").parse().ok()?;
                let patch: u32 = it
                    .next()
                    .and_then(|s| {
                        s.chars()
                            .take_while(|c| c.is_ascii_digit())
                            .collect::<String>()
                            .parse()
                            .ok()
                    })
                    .unwrap_or(0);
                Some(major * 1_000_000 + minor * 10_000 + patch.min(99))
            }
            _ => None,
        }
    }
}

/// Extended host tool catalog covering build orchestrators, language/debug servers,
/// ST official companion tools, and optional flash backends (`T2-01` §2.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum HostToolKind {
    #[serde(rename = "cmake")]
    Cmake,
    #[serde(rename = "ninja")]
    Ninja,
    #[serde(rename = "gnu-make", alias = "make")]
    GnuMake,
    #[serde(rename = "keil-uv4", alias = "uv4")]
    KeilUv4,
    #[serde(rename = "clangd")]
    Clangd,
    #[serde(rename = "arm-none-eabi-gdb")]
    ArmGdb,
    #[serde(rename = "openocd")]
    OpenOcd,
    #[serde(rename = "stm32cubemx")]
    Stm32CubeMx,
    #[serde(rename = "stm32cubeprogrammer-cli")]
    Stm32CubeProgrammerCli,
    #[serde(rename = "pyocd")]
    PyOcd,
    #[serde(rename = "stlink-gdbserver")]
    StLinkGdbServer,
}

impl HostToolKind {
    pub const ALL: &'static [HostToolKind] = &[
        HostToolKind::Cmake,
        HostToolKind::Ninja,
        HostToolKind::GnuMake,
        HostToolKind::KeilUv4,
        HostToolKind::Clangd,
        HostToolKind::ArmGdb,
        HostToolKind::OpenOcd,
        HostToolKind::Stm32CubeMx,
        HostToolKind::Stm32CubeProgrammerCli,
        HostToolKind::PyOcd,
        HostToolKind::StLinkGdbServer,
    ];

    /// Extended host tools beyond the 6 core `ToolKind` rows.
    pub const EXTENDED: &'static [HostToolKind] = &[
        HostToolKind::GnuMake,
        HostToolKind::KeilUv4,
        HostToolKind::Stm32CubeMx,
        HostToolKind::Stm32CubeProgrammerCli,
        HostToolKind::PyOcd,
        HostToolKind::StLinkGdbServer,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            HostToolKind::Cmake => "cmake",
            HostToolKind::Ninja => "ninja",
            HostToolKind::GnuMake => "gnu-make",
            HostToolKind::KeilUv4 => "keil-uv4",
            HostToolKind::Clangd => "clangd",
            HostToolKind::ArmGdb => "arm-none-eabi-gdb",
            HostToolKind::OpenOcd => "openocd",
            HostToolKind::Stm32CubeMx => "stm32cubemx",
            HostToolKind::Stm32CubeProgrammerCli => "stm32cubeprogrammer-cli",
            HostToolKind::PyOcd => "pyocd",
            HostToolKind::StLinkGdbServer => "stlink-gdbserver",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            HostToolKind::Cmake => "CMake",
            HostToolKind::Ninja => "Ninja",
            HostToolKind::GnuMake => "GNU Make",
            HostToolKind::KeilUv4 => "Keil µVision (UV4)",
            HostToolKind::Clangd => "clangd (LSP)",
            HostToolKind::ArmGdb => "Arm GNU GDB",
            HostToolKind::OpenOcd => "OpenOCD",
            HostToolKind::Stm32CubeMx => "STM32CubeMX",
            HostToolKind::Stm32CubeProgrammerCli => "STM32CubeProgrammer CLI",
            HostToolKind::PyOcd => "pyOCD",
            HostToolKind::StLinkGdbServer => "ST-LINK GDB Server",
        }
    }

    pub const fn executable_name(self) -> &'static str {
        #[cfg(windows)]
        {
            match self {
                HostToolKind::Cmake => "cmake.exe",
                HostToolKind::Ninja => "ninja.exe",
                HostToolKind::GnuMake => "make.exe",
                HostToolKind::KeilUv4 => "UV4.exe",
                HostToolKind::Clangd => "clangd.exe",
                HostToolKind::ArmGdb => "arm-none-eabi-gdb.exe",
                HostToolKind::OpenOcd => "openocd.exe",
                HostToolKind::Stm32CubeMx => "STM32CubeMX.exe",
                HostToolKind::Stm32CubeProgrammerCli => "STM32_Programmer_CLI.exe",
                HostToolKind::PyOcd => "pyocd.exe",
                HostToolKind::StLinkGdbServer => "ST-LINK_gdbserver.exe",
            }
        }
        #[cfg(not(windows))]
        {
            match self {
                HostToolKind::Cmake => "cmake",
                HostToolKind::Ninja => "ninja",
                HostToolKind::GnuMake => "make",
                HostToolKind::KeilUv4 => "UV4",
                HostToolKind::Clangd => "clangd",
                HostToolKind::ArmGdb => "arm-none-eabi-gdb",
                HostToolKind::OpenOcd => "openocd",
                HostToolKind::Stm32CubeMx => "STM32CubeMX",
                HostToolKind::Stm32CubeProgrammerCli => "STM32_Programmer_CLI",
                HostToolKind::PyOcd => "pyocd",
                HostToolKind::StLinkGdbServer => "ST-LINK_gdbserver",
            }
        }
    }

    /// GUI applications (`UV4.exe`, `STM32CubeMX.exe`) must NEVER be launched with `--version`
    /// because they open desktop windows instead of printing CLI version banners.
    pub const fn can_spawn_cli_version_probe(self) -> bool {
        !matches!(self, HostToolKind::KeilUv4 | HostToolKind::Stm32CubeMx)
    }

    pub const fn version_args(self) -> &'static [&'static str] {
        match self {
            HostToolKind::StLinkGdbServer => &["--version"],
            HostToolKind::Stm32CubeProgrammerCli => &["--version"],
            HostToolKind::Cmake
            | HostToolKind::Ninja
            | HostToolKind::GnuMake
            | HostToolKind::Clangd
            | HostToolKind::ArmGdb
            | HostToolKind::OpenOcd
            | HostToolKind::PyOcd => &["--version"],
            HostToolKind::KeilUv4 | HostToolKind::Stm32CubeMx => &[],
        }
    }

    pub fn role_badge(self) -> &'static str {
        match self {
            HostToolKind::Cmake | HostToolKind::Ninja | HostToolKind::GnuMake => {
                crate::tr!("core.tools.role_build_core")
            }
            HostToolKind::KeilUv4 => crate::tr!("core.tools.role_keil_ecosystem"),
            HostToolKind::Clangd => crate::tr!("core.tools.role_language_server"),
            HostToolKind::ArmGdb => crate::tr!("core.tools.role_source_debug"),
            HostToolKind::OpenOcd => crate::tr!("core.tools.role_flash_debug"),
            HostToolKind::Stm32CubeMx | HostToolKind::Stm32CubeProgrammerCli => {
                crate::tr!("core.tools.role_st_ecosystem")
            }
            HostToolKind::PyOcd | HostToolKind::StLinkGdbServer => {
                crate::tr!("core.tools.role_optional_backend")
            }
        }
    }

    pub const fn from_tool_kind(kind: ToolKind) -> Option<Self> {
        match kind {
            ToolKind::Cmake => Some(HostToolKind::Cmake),
            ToolKind::Ninja => Some(HostToolKind::Ninja),
            ToolKind::ArmGcc => None,
            ToolKind::ArmGdb => Some(HostToolKind::ArmGdb),
            ToolKind::Clangd => Some(HostToolKind::Clangd),
            ToolKind::OpenOcd => Some(HostToolKind::OpenOcd),
        }
    }

    pub const fn to_tool_kind(self) -> Option<ToolKind> {
        match self {
            HostToolKind::Cmake => Some(ToolKind::Cmake),
            HostToolKind::Ninja => Some(ToolKind::Ninja),
            HostToolKind::ArmGdb => Some(ToolKind::ArmGdb),
            HostToolKind::Clangd => Some(ToolKind::Clangd),
            HostToolKind::OpenOcd => Some(ToolKind::OpenOcd),
            _ => None,
        }
    }
}

/// Structured OpenOCD installation pairing the executable with its matching `-s <scripts_dir>` (`T2-01` / `T2-02`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenOcdInstallation {
    pub executable: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scripts_dir: Option<PathBuf>,
    /// Actual target scripts in this installation, relative to `scripts_dir`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_scripts: Vec<String>,
    pub version: String,
}

impl OpenOcdInstallation {
    /// Returns `-s <scripts_dir>` argv pair when `scripts_dir` is resolved.
    pub fn scripts_search_args(&self) -> Vec<OsString> {
        match &self.scripts_dir {
            Some(dir) => vec![OsString::from("-s"), dir.as_os_str().to_os_string()],
            None => Vec::new(),
        }
    }
}

/// Structured detection entry for a `HostToolKind` (covering shared build, Keil UV4, and ST tools).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostToolDetection {
    pub kind: HostToolKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ToolPathSource>,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Populated for `HostToolKind::OpenOcd`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scripts_dir: Option<PathBuf>,
    /// Populated for `HostToolKind::Stm32CubeProgrammerCli`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_loaders_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl HostToolDetection {
    pub fn missing(kind: HostToolKind) -> Self {
        Self {
            kind,
            path: None,
            source: None,
            available: false,
            version: None,
            scripts_dir: None,
            external_loaders_dir: None,
            detail: None,
        }
    }
}

// -----------------------------------------------------------------------------
// Keil MDK (`TOOLS.INI`) & ST Ecosystem Read-Only Discovery Models (`T2-02`)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeilDiscoveryOrigin {
    UserConfigured,
    WindowsRegistry,
    CommonInstallDir,
    ExtraSearchDir,
}

impl KeilDiscoveryOrigin {
    pub fn label(self) -> &'static str {
        match self {
            KeilDiscoveryOrigin::UserConfigured => crate::tr!("core.tools.source_manual"),
            KeilDiscoveryOrigin::WindowsRegistry => crate::tr!("core.tools.source_registry"),
            KeilDiscoveryOrigin::CommonInstallDir => crate::tr!("core.tools.source_common_dir"),
            KeilDiscoveryOrigin::ExtraSearchDir => crate::tr!("core.tools.source_extra_dir"),
        }
    }
}

/// Explicit readiness classification of a local Keil MDK installation (`T2-02` §2.1):
/// clearly distinguishes MDK 5.37+ setups where AC6 is installed without standalone AC5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeilMdkStatus {
    #[default]
    NotDetected,
    ReadyBoth,
    /// MDK 5.37+ typical state: AC6 ready, standalone AC5 not installed.
    Ac6ReadyAc5Missing,
    Ac5ReadyAc6Missing,
    Uv4OnlyNoCompiler,
}

impl KeilMdkStatus {
    pub fn label(self) -> &'static str {
        match self {
            KeilMdkStatus::NotDetected => crate::tr!("core.tools.keil_status_not_detected"),
            KeilMdkStatus::ReadyBoth => crate::tr!("core.tools.keil_status_ready_both"),
            KeilMdkStatus::Ac6ReadyAc5Missing => crate::tr!("core.tools.keil_status_ac6_only"),
            KeilMdkStatus::Ac5ReadyAc6Missing => crate::tr!("core.tools.keil_status_ac5_only"),
            KeilMdkStatus::Uv4OnlyNoCompiler => crate::tr!("core.tools.keil_status_uv4_only"),
        }
    }

    pub const fn is_detected(self) -> bool {
        !matches!(self, KeilMdkStatus::NotDetected)
    }
}

/// Sanitized read-only metadata extracted from `<MDK_ROOT>\TOOLS.INI`.
///
/// Strictly populated via a technical path/version allowlist; license strings (`LIC0`, `LIC*`,
/// serial numbers, user/organization fields) are dropped at the raw line scanner before allocation.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KeilToolsIniSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mdk_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arm_dir: Option<PathBuf>,
    #[serde(default)]
    pub rte_paths: Vec<PathBuf>,
    #[serde(default)]
    pub registered_compiler_dirs: Vec<PathBuf>,
}

/// Full read-only snapshot of a discovered Keil MDK installation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeilMdkInstallation {
    pub root_dir: PathBuf,
    pub origin: KeilDiscoveryOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools_ini_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uv4_executable: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mdk_version: Option<String>,
    #[serde(default)]
    pub rte_paths: Vec<PathBuf>,
    #[serde(default)]
    pub ac6_roots: Vec<PathBuf>,
    #[serde(default)]
    pub ac5_roots: Vec<PathBuf>,
    pub status: KeilMdkStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredPathAsset {
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredDirAsset {
    pub path: PathBuf,
    pub file_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CubeProgrammerInstallation {
    pub executable: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_loaders_dir: Option<PathBuf>,
    pub external_loader_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StLinkGdbServerInstallation {
    pub executable: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cube_programmer_bin_dir: Option<PathBuf>,
}

/// Independent status of ST official desktop tools (`T2-02` §2.1):
/// each component is checked individually and never inferred from a parent directory.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StEcosystemReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cube_mx: Option<DiscoveredPathAsset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cube_programmer_cli: Option<CubeProgrammerInstallation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_loaders_dir: Option<DiscoveredDirAsset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stlink_gdbserver: Option<StLinkGdbServerInstallation>,
    #[serde(default)]
    pub svd_dirs: Vec<DiscoveredDirAsset>,
}

impl StEcosystemReport {
    pub fn detected_component_count(&self) -> usize {
        usize::from(self.cube_mx.is_some())
            + usize::from(self.cube_programmer_cli.is_some())
            + usize::from(self.external_loaders_dir.is_some())
            + usize::from(self.stlink_gdbserver.is_some())
            + usize::from(!self.svd_dirs.is_empty())
    }
}

/// Parses Keil `TOOLS.INI` raw bytes (UTF-8 / GBK / CP1252) in strictly read-only mode.
///
/// Privacy & Security guarantee:
/// Uses an explicit technical key allowlist (`PATH`, `RTEPATH`, `VERSION`, `ARMCC*`, `ARMCLANG*`)
/// inside `[UV2]`, `[ARM]`, and `[ARMADS]`. License lines (`LIC0=...`, `LIC*`, serials, personal
/// info) are skipped before the `=` value is ever sliced or allocated.
pub fn parse_tools_ini_bytes(raw: &[u8], mdk_root: &Path) -> KeilToolsIniSummary {
    let decoded = if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(&raw[3..]).into_owned()
    } else if let Ok(s) = std::str::from_utf8(raw) {
        s.to_string()
    } else {
        let (cow, _, had_err) = encoding_rs::GBK.decode(raw);
        if !had_err {
            cow.into_owned()
        } else {
            let (cow_win, _, _) = encoding_rs::WINDOWS_1252.decode(raw);
            cow_win.into_owned()
        }
    };
    parse_tools_ini_str(&decoded, mdk_root)
}

pub fn parse_tools_ini_str(text: &str, mdk_root: &Path) -> KeilToolsIniSummary {
    let clean_root = strip_windows_verbatim_prefix(mdk_root);
    let mut summary = KeilToolsIniSummary::default();
    let mut section = String::new();

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[')
            && let Some(end_bracket) = trimmed.find(']')
        {
            section = trimmed[1..end_bracket].trim().to_ascii_uppercase();
            continue;
        }
        if !matches!(section.as_str(), "UV2" | "ARM" | "ARMADS") {
            continue;
        }

        let Some(eq_idx) = trimmed.find('=') else {
            continue;
        };
        let key_upper = trimmed[..eq_idx].trim().to_ascii_uppercase();

        // Explicit allowlist check BEFORE reading `trimmed[eq_idx + 1..]`:
        // `LIC0`, `LIC*`, `SN*`, `ORG`, `NAME`, etc. are unconditionally rejected here.
        let is_allowed_key = matches!(key_upper.as_str(), "PATH" | "RTEPATH" | "VERSION")
            || ((section == "ARM" || section == "ARMADS")
                && (key_upper.starts_with("ARMCC") || key_upper.starts_with("ARMCLANG")));
        if !is_allowed_key {
            continue;
        }

        let raw_val = strip_ini_value_and_comment(&trimmed[eq_idx + 1..]);
        if raw_val.is_empty() {
            continue;
        }

        match key_upper.as_str() {
            "RTEPATH" => {
                let p = resolve_mdk_relative_path(&clean_root, &raw_val);
                if !summary.rte_paths.contains(&p) {
                    summary.rte_paths.push(p);
                }
            }
            "PATH" if section == "ARM" || section == "ARMADS" => {
                summary.arm_dir = Some(resolve_mdk_relative_path(&clean_root, &raw_val));
            }
            "VERSION" if section == "ARM" || section == "ARMADS" => {
                let ver = raw_val.trim_start_matches(['V', 'v']).trim().to_string();
                if !ver.is_empty() {
                    summary.mdk_version = Some(ver);
                }
            }
            _ if key_upper.starts_with("ARMCC") || key_upper.starts_with("ARMCLANG") => {
                // Values in TOOLS.INI may look like `"ARMCLANG" ("V6.24")`, `".\ARM_Compiler_5.06u7"`,
                // `"ARM\ARMCLANG"`, or `"C:\Keil_v5\ARM\ARMCC_506u7"`.
                let sub_token = raw_val.split(',').next().unwrap_or(&raw_val).trim();
                let unquoted = sub_token.trim_matches('"').trim();
                if !unquoted.is_empty() {
                    let clean_rel = unquoted
                        .strip_prefix(".\\")
                        .or_else(|| unquoted.strip_prefix("./"))
                        .unwrap_or(unquoted);
                    let lower_rel = clean_rel.to_ascii_lowercase();
                    let base = if lower_rel.starts_with("arm\\") || lower_rel.starts_with("arm/") {
                        clean_root.as_path()
                    } else {
                        summary.arm_dir.as_deref().unwrap_or(clean_root.as_path())
                    };
                    let resolved = resolve_mdk_relative_path(base, clean_rel);
                    if !summary.registered_compiler_dirs.contains(&resolved) {
                        summary.registered_compiler_dirs.push(resolved);
                    }
                }
            }
            _ => {}
        }
    }

    summary
}

fn strip_ini_value_and_comment(raw_rhs: &str) -> String {
    let trimmed = raw_rhs.trim();
    if let Some(after_open) = trimmed.strip_prefix('"') {
        if let Some(close_idx) = after_open.find('"') {
            return after_open[..close_idx].trim().to_string();
        }
        return after_open.trim().to_string();
    }
    trimmed
        .split(';')
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_string()
}

fn resolve_mdk_relative_path(mdk_root: &Path, raw_path: &str) -> PathBuf {
    let trimmed = raw_path
        .trim()
        .trim_matches('"')
        .trim_end_matches(['\\', '/']);
    let candidate = PathBuf::from(trimmed);
    let joined = if candidate.is_absolute() {
        candidate
    } else {
        mdk_root.join(candidate)
    };
    strip_windows_verbatim_prefix(&joined)
}

// -----------------------------------------------------------------------------
// Portable Project Bindings vs Machine-Local Overrides (`T2-01` §2.1)
// -----------------------------------------------------------------------------

/// Portable CMSIS-Pack dependency declared in `.pinara/project.toml` (never contains local paths).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackRequirement {
    pub vendor: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_prefix: Option<String>,
}

impl PackRequirement {
    pub fn display_label(&self) -> String {
        match &self.version_prefix {
            Some(ver) if !ver.trim().is_empty() => {
                format!("{}.{} (>={})", self.vendor, self.name, ver.trim())
            }
            _ => format!("{}.{}", self.vendor, self.name),
        }
    }

    pub fn validate_no_local_paths(&self, field_ctx: &str) -> Result<(), PinaraError> {
        for (sub, val) in [
            ("vendor", self.vendor.as_str()),
            ("name", self.name.as_str()),
            (
                "version_prefix",
                self.version_prefix.as_deref().unwrap_or_default(),
            ),
        ] {
            if looks_like_filesystem_path(val) {
                return Err(PinaraError::InvalidState(crate::tr!(
                    "core.project.err_project_toolchain_contains_path",
                    field = format!("{field_ctx}.{sub}"),
                    value = val
                )));
            }
        }
        Ok(())
    }
}

/// Portable toolchain binding stored in shared `<workspace>/.pinara/project.toml`
/// (either at `[build.toolchain]` default level or `[build.target_toolchains.<target>]`).
///
/// Strictly stores portable semantics (`family`, `preferred_version_prefix`, `required_packs`).
/// Concrete local `profile_id` mappings and filesystem paths MUST stay in `.pinara/local.toml`
/// or user-level `tools.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectToolchainBinding {
    pub family: CompilerFamily,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_version_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_packs: Vec<PackRequirement>,
}

impl ProjectToolchainBinding {
    pub fn for_family(family: CompilerFamily) -> Self {
        Self {
            family,
            preferred_version_prefix: None,
            required_packs: Vec::new(),
        }
    }

    pub fn summary_label(&self) -> String {
        match self
            .preferred_version_prefix
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(prefix) => format!("{} ({prefix}*)", self.family.short_badge()),
            None => self.family.short_badge().to_string(),
        }
    }

    pub fn validate_no_local_paths(&self, field_ctx: &str) -> Result<(), PinaraError> {
        if let Some(prefix) = &self.preferred_version_prefix
            && looks_like_filesystem_path(prefix)
        {
            return Err(PinaraError::InvalidState(crate::tr!(
                "core.project.err_project_toolchain_contains_path",
                field = format!("{field_ctx}.preferred_version_prefix"),
                value = prefix
            )));
        }
        for (idx, pack) in self.required_packs.iter().enumerate() {
            pack.validate_no_local_paths(&format!("{field_ctx}.required_packs[{idx}]"))?;
        }
        Ok(())
    }
}

/// Returns `true` if `value` looks like a local filesystem path (`C:\...`, `/usr/...`, `..\...`, `*.exe`).
pub fn looks_like_filesystem_path(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.contains('\\') || trimmed.contains('/') {
        return true;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.ends_with(".exe") || lower.ends_with(".cmd") || lower.ends_with(".bat")
}

impl LocalProjectConfig {
    pub fn profile_for_target(&self, target_key: Option<&str>) -> Option<(&str, bool)> {
        if let Some(target) = target_key.map(str::trim).filter(|s| !s.is_empty())
            && let Some(pid) = self.target_toolchain_profiles.get(target)
            && !pid.trim().is_empty()
        {
            return Some((pid.trim(), true));
        }
        self.toolchain_profile
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|pid| (pid, false))
    }

    pub fn set_profile_for_target(&mut self, target_key: Option<&str>, profile_id: Option<String>) {
        let cleaned = profile_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if let Some(target) = target_key.map(str::trim).filter(|s| !s.is_empty()) {
            match cleaned {
                Some(pid) => {
                    self.target_toolchain_profiles
                        .insert(target.to_string(), pid);
                }
                None => {
                    self.target_toolchain_profiles.remove(target);
                }
            }
        } else {
            self.toolchain_profile = cleaned;
        }
    }
}

/// Parses a legacy v0.1 `[build].toolchain_profile` string (e.g. `"arm-gcc-default"`,
/// `"arm-gnu-15.3.1"`, `"keil-ac6-6.22"`, `"keil-ac5-5.06u7"`) into a portable
/// `ProjectToolchainBinding` plus an optional concrete local `profile_id` hint.
pub fn parse_legacy_toolchain_profile_hint(
    raw: &str,
) -> Option<(ProjectToolchainBinding, Option<String>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || looks_like_filesystem_path(trimmed) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();

    let (family, rest) = if let Some(r) = lower
        .strip_prefix("arm-gnu-")
        .or_else(|| lower.strip_prefix("gnu-arm-"))
        .or_else(|| lower.strip_prefix("arm-gcc-"))
    {
        (CompilerFamily::ArmGnu, r)
    } else if lower == "arm-gnu" || lower == "gnu-arm" || lower == "arm-gcc" {
        (CompilerFamily::ArmGnu, "")
    } else if let Some(r) = lower
        .strip_prefix("keil-ac6-")
        .or_else(|| lower.strip_prefix("ac6-"))
    {
        (CompilerFamily::KeilAc6, r)
    } else if lower == "keil-ac6" || lower == "ac6" {
        (CompilerFamily::KeilAc6, "")
    } else if let Some(r) = lower
        .strip_prefix("keil-ac5-")
        .or_else(|| lower.strip_prefix("ac5-"))
    {
        (CompilerFamily::KeilAc5, r)
    } else if lower == "keil-ac5" || lower == "ac5" {
        (CompilerFamily::KeilAc5, "")
    } else if lower.starts_with("esp-idf") {
        (CompilerFamily::EspIdfManaged, "")
    } else {
        return None;
    };

    let version_prefix =
        if rest.is_empty() || rest == "default" || rest == "auto" || rest == "latest" {
            None
        } else {
            // Keep `MAJOR.MINOR` as portable version prefix when `rest` starts with digits.
            let ver_token = rest.split('-').next().unwrap_or(rest);
            ver_token
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit())
                .then(|| {
                    let mut segs = ver_token.split('.');
                    match (segs.next(), segs.next()) {
                        (Some(maj), Some(min)) => format!("{maj}.{min}"),
                        (Some(maj), None) => maj.to_string(),
                        _ => ver_token.to_string(),
                    }
                })
        };

    // Only carry a machine-local profile ID hint when `rest` includes an explicit installation
    // suffix beyond the bare version token (e.g. `13.3.1-4a8c1f09`); plain v0.1 version hints
    // like `arm-gnu-13.3` migrate cleanly as portable `preferred_version_prefix` requirements.
    let local_profile_hint = (!rest.is_empty()
        && rest != "default"
        && rest != "auto"
        && rest != "latest"
        && rest.contains('-'))
    .then(|| trimmed.to_string());

    Some((
        ProjectToolchainBinding {
            family,
            preferred_version_prefix: version_prefix,
            required_packs: Vec::new(),
        },
        local_profile_hint,
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolchainRequirementSource {
    TargetBinding,
    ProjectDefault,
    LegacyProfileHint,
    ProviderImplicit,
}

impl ToolchainRequirementSource {
    pub fn label(self) -> &'static str {
        match self {
            ToolchainRequirementSource::TargetBinding => crate::tr!("core.tools.req_src_target"),
            ToolchainRequirementSource::ProjectDefault => crate::tr!("core.tools.req_src_project"),
            ToolchainRequirementSource::LegacyProfileHint => {
                crate::tr!("core.tools.req_src_legacy")
            }
            ToolchainRequirementSource::ProviderImplicit => {
                crate::tr!("core.tools.req_src_implicit")
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileSelectionSource {
    LocalTargetOverride,
    LocalProjectOverride,
    UserFamilyDefault,
    ProjectRequirementMatch,
    AutoDetectedBest,
    NoneAvailable,
}

impl ProfileSelectionSource {
    pub fn label(self) -> &'static str {
        match self {
            ProfileSelectionSource::LocalTargetOverride => {
                crate::tr!("core.tools.sel_src_local_target")
            }
            ProfileSelectionSource::LocalProjectOverride => {
                crate::tr!("core.tools.sel_src_local_project")
            }
            ProfileSelectionSource::UserFamilyDefault => {
                crate::tr!("core.tools.sel_src_user_default")
            }
            ProfileSelectionSource::ProjectRequirementMatch => {
                crate::tr!("core.tools.sel_src_req_match")
            }
            ProfileSelectionSource::AutoDetectedBest => crate::tr!("core.tools.sel_src_auto"),
            ProfileSelectionSource::NoneAvailable => crate::tr!("core.tools.sel_src_none"),
        }
    }

    pub const fn is_explicit_pin(self) -> bool {
        matches!(
            self,
            ProfileSelectionSource::LocalTargetOverride
                | ProfileSelectionSource::LocalProjectOverride
                | ProfileSelectionSource::ProjectRequirementMatch
        )
    }
}

/// Complete resolution output comparing Project Requirement vs Local Resolution (`T2-01` / `T2-04`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedToolchainSelection {
    pub target_key: Option<String>,
    pub requirement: ProjectToolchainBinding,
    pub requirement_source: ToolchainRequirementSource,
    pub local_requested_profile_id: Option<String>,
    pub selection_source: ProfileSelectionSource,
    pub resolved_profile: Option<CompilerProfileSpec>,
    pub satisfies_requirement: bool,
    pub missing_packs: Vec<PackRequirement>,
    pub warning: Option<String>,
}

/// Resolves the effective `CompilerProfileSpec` for `target_key` by combining:
/// 1. Portable project requirements (`target_toolchains[target]` -> `toolchain` -> legacy `toolchain_profile` -> `implicit_family`);
/// 2. Machine-local `.pinara/local.toml` overrides (`target_toolchain_profiles[target]` -> `toolchain_profile`);
/// 3. User-level `tools.toml` family defaults (`default_profiles[family]`);
/// 4. Discovered `CompilerProfileSpec` catalog + `CmsisPackIndex`.
#[allow(clippy::too_many_arguments)]
pub fn resolve_target_toolchain_profile(
    target_key: Option<&str>,
    project_default: Option<&ProjectToolchainBinding>,
    project_target_map: &BTreeMap<String, ProjectToolchainBinding>,
    legacy_project_hint: Option<&str>,
    implicit_family: CompilerFamily,
    local_config: Option<&LocalProjectConfig>,
    user_family_defaults: &BTreeMap<CompilerFamily, String>,
    available_profiles: &[CompilerProfileSpec],
    pack_index: Option<&CmsisPackIndex>,
) -> ResolvedToolchainSelection {
    let clean_target = target_key
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut legacy_local_hint: Option<String> = None;
    let (requirement, requirement_source) = if let Some(t) = clean_target.as_deref()
        && let Some(binding) = project_target_map.get(t)
    {
        (binding.clone(), ToolchainRequirementSource::TargetBinding)
    } else if let Some(binding) = project_default {
        (binding.clone(), ToolchainRequirementSource::ProjectDefault)
    } else if let Some(raw_legacy) = legacy_project_hint
        && let Some((binding, local_hint)) = parse_legacy_toolchain_profile_hint(raw_legacy)
    {
        legacy_local_hint = local_hint;
        (binding, ToolchainRequirementSource::LegacyProfileHint)
    } else {
        (
            ProjectToolchainBinding::for_family(implicit_family),
            ToolchainRequirementSource::ProviderImplicit,
        )
    };

    let missing_packs: Vec<PackRequirement> = requirement
        .required_packs
        .iter()
        .filter(|req| {
            pack_index
                .and_then(|idx| {
                    idx.find_best_matching_pack(
                        &req.vendor,
                        &req.name,
                        req.version_prefix.as_deref(),
                    )
                })
                .is_none()
        })
        .cloned()
        .collect();

    let desired_family = requirement.family;
    let family_profiles: Vec<&CompilerProfileSpec> = available_profiles
        .iter()
        .filter(|p| p.family == desired_family)
        .collect();

    let explicit_local_pin = local_config.and_then(|lc| {
        lc.profile_for_target(clean_target.as_deref())
            .map(|(pid, is_target)| (pid.to_string(), is_target))
    });
    let local_pin = explicit_local_pin
        .clone()
        .or_else(|| legacy_local_hint.map(|pid| (pid, false)));

    let mut warning: Option<String> = None;
    let mut resolved_profile: Option<CompilerProfileSpec> = None;
    let mut selection_source = ProfileSelectionSource::NoneAvailable;
    let local_requested_profile_id = local_pin.as_ref().map(|(pid, _)| pid.clone());

    // 1. Machine-local `.pinara/local.toml` target or project override
    if let Some((ref pinned_id, is_target_pin)) = local_pin
        && let Some(found) = available_profiles
            .iter()
            .find(|p| p.profile_id.eq_ignore_ascii_case(pinned_id))
    {
        resolved_profile = Some(found.clone());
        selection_source = if is_target_pin {
            ProfileSelectionSource::LocalTargetOverride
        } else {
            ProfileSelectionSource::LocalProjectOverride
        };
    }

    // If `.pinara/local.toml` explicitly bound this Target/project to a local installation ID
    // and that installation has been removed, report it as missing rather than silently switching
    // to a different installation of the same version (`T2-01` P2-1).
    let explicit_local_pin_missing = explicit_local_pin.is_some() && resolved_profile.is_none();

    // 2. Project preferred_version_prefix match (if not blocked by a missing explicit local pin)
    if !explicit_local_pin_missing
        && resolved_profile.is_none()
        && let Some(prefix) = requirement
            .preferred_version_prefix
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        && let Some(found) = family_profiles
            .iter()
            .copied()
            .find(|p| p.matches_version_prefix(prefix))
    {
        resolved_profile = Some(found.clone());
        selection_source = ProfileSelectionSource::ProjectRequirementMatch;
    }

    // 3. User-level default profile for this CompilerFamily (`tools.toml`)
    if !explicit_local_pin_missing
        && resolved_profile.is_none()
        && let Some(default_id) = user_family_defaults.get(&desired_family)
        && let Some(found) = family_profiles
            .iter()
            .copied()
            .find(|p| p.profile_id.eq_ignore_ascii_case(default_id))
    {
        resolved_profile = Some(found.clone());
        selection_source = ProfileSelectionSource::UserFamilyDefault;
    }

    // 4. Auto-detected first available profile of the required family
    if !explicit_local_pin_missing
        && resolved_profile.is_none()
        && let Some(first) = family_profiles.first().copied()
    {
        resolved_profile = Some(first.clone());
        selection_source = ProfileSelectionSource::AutoDetectedBest;
    }

    // Build clear diagnostic warning if local pin was missing or requirement wasn't fully met.
    if let Some((pinned_id, _)) = &explicit_local_pin
        && explicit_local_pin_missing
    {
        warning = Some(crate::tr!(
            "core.tools.resolve_warn_local_bound_missing",
            profile_id = pinned_id
        ));
    } else if let Some((pinned_id, _)) = &local_pin
        && !matches!(
            selection_source,
            ProfileSelectionSource::LocalTargetOverride
                | ProfileSelectionSource::LocalProjectOverride
        )
    {
        warning = Some(match &resolved_profile {
            Some(fallback) => crate::tr!(
                "core.tools.resolve_warn_local_missing",
                profile_id = pinned_id,
                fallback = fallback.profile_id
            ),
            None => crate::tr!(
                "core.tools.resolve_warn_local_missing_none",
                profile_id = pinned_id
            ),
        });
    }

    let satisfies_family = resolved_profile
        .as_ref()
        .is_some_and(|p| p.family == desired_family);
    let satisfies_prefix = match (
        &resolved_profile,
        requirement
            .preferred_version_prefix
            .as_deref()
            .filter(|s| !s.trim().is_empty()),
    ) {
        (Some(prof), Some(prefix)) => prof.matches_version_prefix(prefix),
        (Some(_), None) => true,
        (None, _) => false,
    };

    if warning.is_none() {
        if resolved_profile.is_none() && desired_family != CompilerFamily::EspIdfManaged {
            warning = Some(crate::tr!(
                "core.tools.resolve_warn_family_missing",
                family = desired_family.display_name()
            ));
        } else if let (Some(prof), Some(prefix)) = (
            &resolved_profile,
            requirement
                .preferred_version_prefix
                .as_deref()
                .filter(|s| !s.trim().is_empty()),
        ) && !satisfies_prefix
        {
            warning = Some(crate::tr!(
                "core.tools.resolve_warn_version_mismatch",
                family = desired_family.short_badge(),
                prefix = prefix,
                actual = prof.detected_version
            ));
        }
    }

    ResolvedToolchainSelection {
        target_key: clean_target,
        requirement,
        requirement_source,
        local_requested_profile_id,
        selection_source,
        resolved_profile,
        satisfies_requirement: satisfies_family && satisfies_prefix && missing_packs.is_empty(),
        missing_packs,
        warning,
    }
}

// -----------------------------------------------------------------------------
// Compiler & Extended Host Tool Version Output Parsers
// -----------------------------------------------------------------------------

/// Parses `--version` / `--vsn` output for `ArmGnu`, `KeilAc6` (`armclang`), and `KeilAc5` (`armcc`).
pub fn parse_compiler_version_output(
    family: CompilerFamily,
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

    match family {
        CompilerFamily::ArmGnu => parse_tool_version(ToolKind::ArmGcc, combined_output),
        CompilerFamily::KeilAc6 => {
            // Typical `armclang.exe --version` lines:
            // `Component: Arm Compiler for Embedded 6.24`
            // `Component: ARM Compiler 6.16`
            // `Arm Compiler for Embedded 6.19 ...`
            let is_armcc_tool = lines.iter().any(|l| {
                let low = l.to_ascii_lowercase();
                (low.starts_with("tool:") && low.contains("armcc"))
                    || low.contains("arm c/c++ compiler")
            });
            if is_armcc_tool {
                return ToolVersionParseResult::IdentityMismatch {
                    first_line: first_line.to_string(),
                };
            }
            for &line in &lines {
                let lower = line.to_ascii_lowercase();
                for marker in [
                    "arm compiler for embedded ",
                    "arm compiler ",
                    "armclang version ",
                    "compilerversion:",
                ] {
                    if let Some(pos) = lower.find(marker) {
                        let tail = line[pos + marker.len()..].trim();
                        if let Some(ver) = extract_leading_dotted_version(tail)
                            && !ver.starts_with("5.")
                            && !ver.starts_with("4.")
                            && ver
                                .split('.')
                                .next()
                                .and_then(|s| s.parse::<u32>().ok())
                                .is_some_and(|maj| maj >= 6)
                        {
                            return ToolVersionParseResult::Matched {
                                version: ver,
                                version_line: line.to_string(),
                            };
                        }
                    }
                }
            }
            ToolVersionParseResult::IdentityMismatch {
                first_line: first_line.to_string(),
            }
        }
        CompilerFamily::KeilAc5 => {
            // Real Windows MDK `armcc.exe --vsn` multi-line banner:
            //   `Product: MDK Plus 5.43`
            //   `Component: ARM Compiler 5.06 update 7 (build 960)`
            //   `Tool: armcc [4d365d]`
            // as well as single-line banners:
            //   `ARM C/C++ Compiler, 5.06 update 7 (build 960)`
            //   `CompilerVersion: V5.06 update 7 (build 960)`
            let is_armclang_tool = lines.iter().any(|l| {
                let low = l.to_ascii_lowercase();
                low.contains("armclang") || low.contains("arm compiler for embedded")
            });
            if is_armclang_tool {
                return ToolVersionParseResult::IdentityMismatch {
                    first_line: first_line.to_string(),
                };
            }
            let has_armcc_tool_line = lines
                .iter()
                .any(|l| l.to_ascii_lowercase().contains("armcc"));
            for &line in &lines {
                let lower = line.to_ascii_lowercase();
                let is_ac5_component = lower.contains("arm compiler ")
                    && (has_armcc_tool_line
                        || lower.contains("arm compiler 5.")
                        || lower.contains("arm compiler v5.")
                        || lower.contains("arm compiler 4."));
                if (lower.contains("arm c/c++ compiler")
                    || lower.contains("arm/thumb c/c++ compiler")
                    || lower.contains("compilerversion:")
                    || lower.contains("armcc")
                    || is_ac5_component)
                    && let Some(ver) = extract_ac5_version(line)
                    && (ver.starts_with("5.") || ver.starts_with("4.") || has_armcc_tool_line)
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
        CompilerFamily::EspIdfManaged => ToolVersionParseResult::Matched {
            version: first_line.to_string(),
            version_line: first_line.to_string(),
        },
    }
}

/// Parses `--version` output for `HostToolKind` CLI tools.
pub fn parse_host_tool_version(
    kind: HostToolKind,
    combined_output: &str,
) -> ToolVersionParseResult {
    if let Some(core_kind) = kind.to_tool_kind() {
        return parse_tool_version(core_kind, combined_output);
    }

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
        HostToolKind::GnuMake => {
            for &line in &lines {
                let lower = line.to_ascii_lowercase();
                if let Some(pos) = lower.find("gnu make ") {
                    let tail = line[pos + "gnu make ".len()..].trim();
                    if let Some(ver) = extract_leading_dotted_version(tail) {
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
        HostToolKind::Stm32CubeProgrammerCli => {
            for &line in &lines {
                let lower = line.to_ascii_lowercase();
                if (lower.contains("stm32cubeprogrammer") || lower.contains("programmer version"))
                    && let Some(ver) = find_any_dotted_version(line)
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
        HostToolKind::PyOcd => {
            for &line in &lines {
                if let Some(ver) = extract_leading_dotted_version(line.trim_start_matches("pyocd "))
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
        HostToolKind::StLinkGdbServer => {
            for &line in &lines {
                let lower = line.to_ascii_lowercase();
                if (lower.contains("st-link")
                    || lower.contains("gdb server")
                    || lower.contains("version"))
                    && let Some(ver) = find_any_dotted_version(line)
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
        _ => ToolVersionParseResult::IdentityMismatch {
            first_line: first_line.to_string(),
        },
    }
}

pub fn sanitize_profile_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = false;
    for ch in raw.trim().trim_start_matches(['v', 'V']).chars() {
        if ch.is_ascii_alphanumeric() || ch == '.' {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('-');
            prev_sep = true;
        }
    }
    out.trim_matches(['-', '.']).to_string()
}

fn extract_leading_dotted_version(text: &str) -> Option<String> {
    let tok = text
        .split_whitespace()
        .next()?
        .trim_start_matches(['v', 'V'])
        .trim_end_matches([',', ';', ')', ']']);
    let mut chars = tok.chars();
    if !chars.next()?.is_ascii_digit() || !tok.contains('.') {
        return None;
    }
    tok.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
        .then(|| tok.to_string())
}

fn find_any_dotted_version(line: &str) -> Option<String> {
    line.split_whitespace()
        .find_map(extract_leading_dotted_version)
}

fn extract_ac5_version(line: &str) -> Option<String> {
    let base = find_any_dotted_version(line)?;
    let lower = line.to_ascii_lowercase();
    if let Some(upd_pos) = lower.find("update ") {
        let after = lower[upd_pos + "update ".len()..].trim();
        let upd_digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !upd_digits.is_empty() {
            return Some(format!("{base}u{upd_digits}"));
        }
    }
    Some(base)
}

fn extract_parenthesized_build_number(line: &str) -> Option<u32> {
    let lower = line.to_ascii_lowercase();
    let pos = lower.find("build ")?;
    let after = lower[pos + "build ".len()..].trim();
    let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u32>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_ini_parser_extracts_paths_and_strictly_drops_license_strings() {
        let synthetic_ini = r#"
[UV2]
ORGANIZATION="Private Corp"
NAME="Alice Developer", "alice@example.com"
RTEPATH="C:\Users\Alice\AppData\Local\Arm\Packs"
LIC0=XXXXX-YYYYY-SECRET-LICENSE-DO-NOT-TOUCH-ZZZZZ
LIC1=SECOND-SECRET-KEY-99999

[ARM]
PATH="C:\Keil_v5\ARM\"
VERSION=5.39
ARMCLANG_622="ARM\ARMCLANG"
BOOK0=UV4\RELEASE_NOTES.HTM("uVision Release Notes")
SN=123456789-CONFIDENTIAL
"#;

        let parsed = parse_tools_ini_bytes(synthetic_ini.as_bytes(), Path::new(r"C:\Keil_v5"));
        assert_eq!(parsed.mdk_version.as_deref(), Some("5.39"));
        assert_eq!(parsed.arm_dir, Some(PathBuf::from(r"C:\Keil_v5\ARM")));
        assert_eq!(
            parsed.rte_paths,
            vec![PathBuf::from(r"C:\Users\Alice\AppData\Local\Arm\Packs")]
        );
        assert_eq!(
            parsed.registered_compiler_dirs,
            vec![PathBuf::from(r"C:\Keil_v5\ARM\ARMCLANG")]
        );

        let debug_dump = format!("{parsed:?}");
        let json_dump = serde_json::to_string(&parsed).unwrap();
        for forbidden in [
            "LIC0",
            "LIC1",
            "SECRET-LICENSE",
            "SECOND-SECRET-KEY",
            "CONFIDENTIAL",
            "Alice Developer",
            "alice@example.com",
            "Private Corp",
        ] {
            assert!(!debug_dump.contains(forbidden), "leaked {forbidden}");
            assert!(!json_dump.contains(forbidden), "leaked {forbidden}");
        }
    }

    #[test]
    fn parses_ac6_and_ac5_compiler_version_outputs_and_macro_numbers() {
        let ac6_out = "Product: Keil MDK Community (non-commercial free of charge)\nComponent: Arm Compiler for Embedded 6.22\nTool: armclang [5ee92100]\n";
        assert_eq!(
            parse_compiler_version_output(CompilerFamily::KeilAc6, ac6_out),
            ToolVersionParseResult::Matched {
                version: "6.22".to_string(),
                version_line: "Component: Arm Compiler for Embedded 6.22".to_string(),
            }
        );

        let ac5_out = "Product: MDK Plus 5.43\nComponent: ARM Compiler 5.06 update 7 (build 960)\nTool: armcc [4d365d]\n";
        assert_eq!(
            parse_compiler_version_output(CompilerFamily::KeilAc5, ac5_out),
            ToolVersionParseResult::Matched {
                version: "5.06u7".to_string(),
                version_line: "Component: ARM Compiler 5.06 update 7 (build 960)".to_string(),
            }
        );
        let ac5_alt = "ARM C/C++ Compiler, 5.06 update 7 (build 960)\n";
        assert_eq!(
            parse_compiler_version_output(CompilerFamily::KeilAc5, ac5_alt),
            ToolVersionParseResult::Matched {
                version: "5.06u7".to_string(),
                version_line: "ARM C/C++ Compiler, 5.06 update 7 (build 960)".to_string(),
            }
        );
        // Reject AC6 output when probing for AC5, and reject AC5 output when probing for AC6
        assert!(matches!(
            parse_compiler_version_output(CompilerFamily::KeilAc5, ac6_out),
            ToolVersionParseResult::IdentityMismatch { .. }
        ));
        assert!(matches!(
            parse_compiler_version_output(CompilerFamily::KeilAc6, ac5_out),
            ToolVersionParseResult::IdentityMismatch { .. }
        ));

        let spec = CompilerProfileSpec {
            profile_id: "keil-ac5-5.06u7".into(),
            family: CompilerFamily::KeilAc5,
            root_dir: PathBuf::from(r"C:\Keil_v5\ARM\ARMCC"),
            compiler_c: PathBuf::from(r"C:\Keil_v5\ARM\ARMCC\bin\armcc.exe"),
            compiler_cxx: Some(PathBuf::from(r"C:\Keil_v5\ARM\ARMCC\bin\armcc.exe")),
            assembler: PathBuf::from(r"C:\Keil_v5\ARM\ARMCC\bin\armasm.exe"),
            linker: PathBuf::from(r"C:\Keil_v5\ARM\ARMCC\bin\armlink.exe"),
            objcopy_or_fromelf: Some(PathBuf::from(r"C:\Keil_v5\ARM\ARMCC\bin\fromelf.exe")),
            detected_version: "5.06u7".into(),
            raw_version_line: "ARM C/C++ Compiler, 5.06 update 7 (build 960)".into(),
            system_include_dirs: vec![PathBuf::from(r"C:\Keil_v5\ARM\ARMCC\include")],
            source: ToolPathSource::CommonInstallDir,
        };
        assert_eq!(spec.armcc_version_macro_value(), Some(5_060_960));
    }

    #[test]
    fn resolves_per_target_profile_and_rejects_paths_in_portable_binding() {
        let bad_binding = ProjectToolchainBinding {
            family: CompilerFamily::ArmGnu,
            preferred_version_prefix: Some(r"C:\Toolchains\arm-gnu\bin\gcc.exe".into()),
            required_packs: Vec::new(),
        };
        assert!(
            bad_binding
                .validate_no_local_paths("build.toolchain")
                .is_err()
        );

        let gnu_14 = CompilerProfileSpec {
            profile_id: "arm-gnu-14.2.1".into(),
            family: CompilerFamily::ArmGnu,
            root_dir: PathBuf::from(r"D:\Arm\14.2"),
            compiler_c: PathBuf::from(r"D:\Arm\14.2\bin\arm-none-eabi-gcc.exe"),
            compiler_cxx: None,
            assembler: PathBuf::from(r"D:\Arm\14.2\bin\arm-none-eabi-gcc.exe"),
            linker: PathBuf::from(r"D:\Arm\14.2\bin\arm-none-eabi-gcc.exe"),
            objcopy_or_fromelf: None,
            detected_version: "14.2.1".into(),
            raw_version_line: "arm-none-eabi-gcc 14.2.1".into(),
            system_include_dirs: Vec::new(),
            source: ToolPathSource::ExtraSearchDir,
        };
        let gnu_15 = CompilerProfileSpec {
            profile_id: "arm-gnu-15.3.1".into(),
            detected_version: "15.3.1".into(),
            root_dir: PathBuf::from(r"D:\Arm\15.3"),
            compiler_c: PathBuf::from(r"D:\Arm\15.3\bin\arm-none-eabi-gcc.exe"),
            ..gnu_14.clone()
        };
        let profiles = vec![gnu_15.clone(), gnu_14.clone()];

        let mut target_bindings = BTreeMap::new();
        target_bindings.insert(
            "bootloader.elf".to_string(),
            ProjectToolchainBinding {
                family: CompilerFamily::ArmGnu,
                preferred_version_prefix: Some("14.2".into()),
                required_packs: Vec::new(),
            },
        );
        let mut local_cfg = LocalProjectConfig::default();
        local_cfg.set_profile_for_target(Some("app.elf"), Some("arm-gnu-14.2.1".into()));

        // `bootloader.elf` matches project requirement `14.2`
        let boot_sel = resolve_target_toolchain_profile(
            Some("bootloader.elf"),
            None,
            &target_bindings,
            None,
            CompilerFamily::ArmGnu,
            Some(&local_cfg),
            &BTreeMap::new(),
            &profiles,
            None,
        );
        assert_eq!(
            boot_sel.selection_source,
            ProfileSelectionSource::ProjectRequirementMatch
        );
        assert_eq!(
            boot_sel
                .resolved_profile
                .as_ref()
                .map(|p| p.profile_id.as_str()),
            Some("arm-gnu-14.2.1")
        );
        assert!(boot_sel.satisfies_requirement);

        // `app.elf` uses machine-local target override from `.pinara/local.toml`
        let app_sel = resolve_target_toolchain_profile(
            Some("app.elf"),
            None,
            &target_bindings,
            None,
            CompilerFamily::ArmGnu,
            Some(&local_cfg),
            &BTreeMap::new(),
            &profiles,
            None,
        );
        assert_eq!(
            app_sel.selection_source,
            ProfileSelectionSource::LocalTargetOverride
        );
        assert_eq!(
            app_sel
                .resolved_profile
                .as_ref()
                .map(|p| p.profile_id.as_str()),
            Some("arm-gnu-14.2.1")
        );
    }
}
