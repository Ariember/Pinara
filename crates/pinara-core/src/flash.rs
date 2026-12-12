use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::artifact::{BuildArtifact, ElfLoadSegment, ProgramImageFormat, ProgramImageRef};
use crate::diagnostics::normalize_lexical_path;
use crate::elf_size::{MemoryRegionKind, MemoryRegionSpec};
use crate::error::PinaraError;
use crate::svd::SvdAssetRef;
use crate::workspace::{FilePathKey, strip_windows_verbatim_prefix};

/// Current schema version for persisted `FlashRecord` JSON files.
pub const FLASH_RECORD_SCHEMA_VERSION: u32 = 1;

/// Default wall-clock timeout (seconds) for an OpenOCD flash + verify + reset invocation.
pub const DEFAULT_FLASH_TIMEOUT_SECS: u64 = 120;

/// Default wall-clock timeout (seconds) for an explicit OpenOCD target connection check.
pub const DEFAULT_PROBE_CHECK_TIMEOUT_SECS: u64 = 20;

/// Default maximum number of raw OpenOCD log lines persisted inside a `FlashRecord`.
pub const DEFAULT_FLASH_LOG_TAIL_LINES: usize = 200;

/// Well-known profile IDs shipped in the built-in catalog.
pub struct VerifiedProfileIds;

impl VerifiedProfileIds {
    /// Hardware-verified on Windows 11 x64 with xPack OpenOCD 0.12.0-7 + ST-LINK/V2 (FW V2J46S7)
    /// + STM32F103 Medium-density (64 KiB Flash, Cortex-M3 r1p1).
    pub const STM32F103_MD_STLINK: &'static str = "stm32f103_md_stlink";

    /// Experimental profile matching the offline Cortex-M4 fixture (`fixtures/projects/stm32_minimal_c`).
    pub const STM32F4X_STLINK_EXPERIMENTAL: &'static str = "stm32f4x_stlink";
}

/// Support level declared for a board/MCU + probe profile.
///
/// Only combinations verified on real hardware may be marked `Verified`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupportTier {
    Verified,
    Experimental,
}

impl SupportTier {
    pub fn label(self) -> &'static str {
        match self {
            SupportTier::Verified => crate::tr!("core.flash.tier_verified"),
            SupportTier::Experimental => crate::tr!("core.flash.tier_experimental"),
        }
    }
}

/// Hardware debug probe family supported by OpenOCD interface scripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeKind {
    StLink,
    CmsisDap,
    JLink,
    Custom,
}

impl ProbeKind {
    pub fn label(self) -> &'static str {
        match self {
            ProbeKind::StLink => "ST-LINK",
            ProbeKind::CmsisDap => "CMSIS-DAP",
            ProbeKind::JLink => "J-Link",
            ProbeKind::Custom => crate::tr!("core.flash.probe_custom"),
        }
    }

    pub const fn default_interface_script(self) -> Option<&'static str> {
        match self {
            ProbeKind::StLink => Some("interface/stlink.cfg"),
            ProbeKind::CmsisDap => Some("interface/cmsis-dap.cfg"),
            ProbeKind::JLink => Some("interface/jlink.cfg"),
            ProbeKind::Custom => None,
        }
    }
}

/// Physical debug transport selected in OpenOCD (`transport select <swd|jtag>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DebugTransport {
    #[default]
    Swd,
    Jtag,
}

impl DebugTransport {
    pub const fn openocd_name(self) -> &'static str {
        match self {
            DebugTransport::Swd => "swd",
            DebugTransport::Jtag => "jtag",
        }
    }
}

/// STM32 family classification governing OpenOCD target scripts, CPU TAP names, and memory bases (§5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stm32FamilyKind {
    Stm32F0,
    Stm32F1,
    Stm32F3,
    Stm32F4,
    Stm32F7,
    Stm32G0,
    Stm32G4,
    Stm32L0,
    Stm32L4,
    Stm32H7,
    Custom,
}

impl Stm32FamilyKind {
    pub const fn openocd_target_script(self) -> Option<&'static str> {
        match self {
            Stm32FamilyKind::Stm32F0 => Some("target/stm32f0x.cfg"),
            Stm32FamilyKind::Stm32F1 => Some("target/stm32f1x.cfg"),
            Stm32FamilyKind::Stm32F3 => Some("target/stm32f3x.cfg"),
            Stm32FamilyKind::Stm32F4 => Some("target/stm32f4x.cfg"),
            Stm32FamilyKind::Stm32F7 => Some("target/stm32f7x.cfg"),
            Stm32FamilyKind::Stm32G0 => Some("target/stm32g0x.cfg"),
            Stm32FamilyKind::Stm32G4 => Some("target/stm32g4x.cfg"),
            Stm32FamilyKind::Stm32L0 => Some("target/stm32l0.cfg"),
            Stm32FamilyKind::Stm32L4 => Some("target/stm32l4x.cfg"),
            Stm32FamilyKind::Stm32H7 => Some("target/stm32h7x.cfg"),
            Stm32FamilyKind::Custom => None,
        }
    }

    pub const fn default_cpu_tap_name(self) -> Option<&'static str> {
        match self {
            Stm32FamilyKind::Stm32F0 => Some("stm32f0x.cpu"),
            Stm32FamilyKind::Stm32F1 => Some("stm32f1x.cpu"),
            Stm32FamilyKind::Stm32F3 => Some("stm32f3x.cpu"),
            Stm32FamilyKind::Stm32F4 => Some("stm32f4x.cpu"),
            Stm32FamilyKind::Stm32F7 => Some("stm32f7x.cpu"),
            Stm32FamilyKind::Stm32G0 => Some("stm32g0x.cpu"),
            Stm32FamilyKind::Stm32G4 => Some("stm32g4x.cpu"),
            Stm32FamilyKind::Stm32L0 => Some("stm32l0.cpu"),
            Stm32FamilyKind::Stm32L4 => Some("stm32l4x.cpu"),
            Stm32FamilyKind::Stm32H7 => Some("stm32h7x.cpu0"),
            Stm32FamilyKind::Custom => None,
        }
    }

    pub const fn default_sram_base(self) -> u64 {
        match self {
            Stm32FamilyKind::Stm32H7 => 0x2400_0000,
            _ => 0x2000_0000,
        }
    }

    pub fn from_chip_name(name: &str) -> Option<Self> {
        let upper = name.trim().to_ascii_uppercase();
        let rest = upper.strip_prefix("STM32")?;
        if rest.starts_with("F0") {
            Some(Self::Stm32F0)
        } else if rest.starts_with("F1") {
            Some(Self::Stm32F1)
        } else if rest.starts_with("F3") {
            Some(Self::Stm32F3)
        } else if rest.starts_with("F4") {
            Some(Self::Stm32F4)
        } else if rest.starts_with("F7") {
            Some(Self::Stm32F7)
        } else if rest.starts_with("G0") {
            Some(Self::Stm32G0)
        } else if rest.starts_with("G4") {
            Some(Self::Stm32G4)
        } else if rest.starts_with("L0") {
            Some(Self::Stm32L0)
        } else if rest.starts_with("L4") {
            Some(Self::Stm32L4)
        } else if rest.starts_with("H7") {
            Some(Self::Stm32H7)
        } else {
            None
        }
    }

    pub fn from_target_script(script: &str) -> Self {
        let lower = script.trim().to_ascii_lowercase();
        if lower.contains("stm32f0") {
            Self::Stm32F0
        } else if lower.contains("stm32f1") {
            Self::Stm32F1
        } else if lower.contains("stm32f3") {
            Self::Stm32F3
        } else if lower.contains("stm32f4") {
            Self::Stm32F4
        } else if lower.contains("stm32f7") {
            Self::Stm32F7
        } else if lower.contains("stm32g0") {
            Self::Stm32G0
        } else if lower.contains("stm32g4") {
            Self::Stm32G4
        } else if lower.contains("stm32l0") {
            Self::Stm32L0
        } else if lower.contains("stm32l4") {
            Self::Stm32L4
        } else if lower.contains("stm32h7") {
            Self::Stm32H7
        } else {
            Self::Custom
        }
    }
}

/// Concrete device programming/debugging backend selected by `DeviceBackendRouter` (§5.1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceBackendKind {
    #[default]
    OpenOcd,
    CubeProgrammerCli,
    PyOcdPack,
}

impl DeviceBackendKind {
    pub fn label(self) -> &'static str {
        match self {
            DeviceBackendKind::OpenOcd => crate::tr!("core.flash.backend_openocd"),
            DeviceBackendKind::CubeProgrammerCli => {
                crate::tr!("core.flash.backend_cube_programmer")
            }
            DeviceBackendKind::PyOcdPack => crate::tr!("core.flash.backend_pyocd"),
        }
    }
}

/// User or project backend routing preference (`auto` by default).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceBackendPreference {
    #[default]
    Auto,
    OpenOcd,
    CubeProgrammerCli,
    PyOcdPack,
}

impl DeviceBackendPreference {
    pub const ALL: &'static [DeviceBackendPreference] = &[
        DeviceBackendPreference::Auto,
        DeviceBackendPreference::OpenOcd,
        DeviceBackendPreference::CubeProgrammerCli,
        DeviceBackendPreference::PyOcdPack,
    ];

    pub fn label(self) -> &'static str {
        match self {
            DeviceBackendPreference::Auto => crate::tr!("core.flash.backend_pref_auto"),
            DeviceBackendPreference::OpenOcd => DeviceBackendKind::OpenOcd.label(),
            DeviceBackendPreference::CubeProgrammerCli => {
                DeviceBackendKind::CubeProgrammerCli.label()
            }
            DeviceBackendPreference::PyOcdPack => DeviceBackendKind::PyOcdPack.label(),
        }
    }
}

/// Probe-agnostic target chip specification stored in `.pinara/project.toml` or derived from `.ioc` / `.uvprojx` (§5.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetChipSpec {
    pub chip_id: String,
    pub chip_name: String,
    pub display_name: String,
    pub family: Stm32FamilyKind,
    pub target_script: String,
    pub cpu_tap_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pyocd_target: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub memory_regions: Vec<MemoryRegionSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub svd_source: Option<SvdAssetRef>,
    #[serde(default = "default_true_bool")]
    pub openocd_native_flash_supported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_loader: Option<PathBuf>,
    #[serde(default)]
    pub transport: DebugTransport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_speed_khz: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_device_id: Option<String>,
    #[serde(default)]
    pub notes: String,
}

const fn default_true_bool() -> bool {
    true
}

impl TargetChipSpec {
    pub fn validate(&self) -> Result<(), PinaraError> {
        if self.chip_id.trim().is_empty() {
            return Err(PinaraError::InvalidState(
                crate::tr!("core.flash.err_chip_id_empty").to_string(),
            ));
        }
        for (field, val) in [
            ("chip_name", self.chip_name.as_str()),
            ("target_script", self.target_script.as_str()),
            ("cpu_tap_name", self.cpu_tap_name.as_str()),
        ] {
            if val.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
                return Err(PinaraError::InvalidState(crate::tr!(
                    "core.flash.err_chip_control_char",
                    id = self.chip_id,
                    field = field
                )));
            }
        }
        if let Some(target) = &self.pyocd_target
            && target.chars().any(|c| matches!(c, '\0' | '\r' | '\n'))
        {
            return Err(PinaraError::InvalidState(crate::tr!(
                "core.flash.err_chip_control_char",
                id = self.chip_id,
                field = "pyocd_target"
            )));
        }
        if matches!(self.adapter_speed_khz, Some(0)) {
            return Err(PinaraError::InvalidState(crate::tr!(
                "core.flash.err_profile_speed_zero",
                id = self.chip_id
            )));
        }
        Ok(())
    }

    pub fn flash_size_kib(&self) -> Option<u32> {
        let total: u64 = self
            .memory_regions
            .iter()
            .filter(|r| r.kind == MemoryRegionKind::Flash && r.size_bytes() > 0)
            .map(|r| r.size_bytes())
            .sum();
        (total >= 1024).then_some((total / 1024) as u32)
    }

    pub fn ram_size_kib(&self) -> Option<u32> {
        let total: u64 = self
            .memory_regions
            .iter()
            .filter(|r| r.kind.is_internal_ram() && r.size_bytes() > 0)
            .map(|r| r.size_bytes())
            .sum();
        (total >= 1024).then_some((total / 1024) as u32)
    }

    fn set_openocd_target(&mut self, script: &str) {
        if self.target_script != script {
            self.target_script = script.to_owned();
            // A custom script chooses its own TAP. Do not reuse a different family's CPU.
            self.cpu_tap_name.clear();
        }
        self.openocd_native_flash_supported = !script.is_empty();
    }

    /// OpenOCD Tcl expression referring to the primary debug CPU TAP (`stm32f1x.cpu`, `stm32h7x.cpu0`, etc.).
    pub fn effective_cpu_tap_expression(&self) -> &str {
        let trimmed = self.cpu_tap_name.trim();
        if trimmed.is_empty()
            || trimmed
                .chars()
                .any(|c| !c.is_ascii_alphanumeric() && !matches!(c, '.' | '_' | '-'))
        {
            "[target current]"
        } else {
            trimmed
        }
    }

    /// Computes the honest hardware verification tier for the `(chip, probe, backend)` triple (§5.1).
    pub fn support_tier_for(
        &self,
        probe_kind: ProbeKind,
        backend: DeviceBackendKind,
    ) -> SupportTier {
        evaluate_support_tier(self, probe_kind, backend)
    }

    /// Synthesizes a compatible `DeviceProfile` for the given `probe_kind` and `backend`.
    pub fn to_device_profile(
        &self,
        probe_kind: ProbeKind,
        backend: DeviceBackendKind,
    ) -> DeviceProfile {
        let adapter_suffix = match probe_kind {
            ProbeKind::StLink => "stlink",
            ProbeKind::CmsisDap => "cmsis_dap",
            ProbeKind::JLink => "jlink",
            ProbeKind::Custom => "custom",
        };
        let support_tier = self.support_tier_for(probe_kind, backend);
        DeviceProfile {
            id: format!("{}_{}", self.chip_id, adapter_suffix),
            display_name: format!("{} + {}", self.display_name, probe_kind.label()),
            support_tier,
            mcu_family: self.chip_name.clone(),
            flash_size_kib: self.flash_size_kib(),
            ram_size_kib: self.ram_size_kib(),
            probe_kind,
            interface_script: probe_kind
                .default_interface_script()
                .unwrap_or("interface/stlink.cfg")
                .to_string(),
            transport: self.transport,
            target_script: self.target_script.clone(),
            adapter_speed_khz: self.adapter_speed_khz,
            expected_device_id: self.expected_device_id.clone(),
            notes: self.notes.clone(),
        }
    }
}

/// Evaluates the hardware verification tier for `(chip, probe_kind, backend)`.
/// Only triples physically verified on real hardware may return `SupportTier::Verified` (§5.1).
pub fn evaluate_support_tier(
    chip: &TargetChipSpec,
    probe_kind: ProbeKind,
    backend: DeviceBackendKind,
) -> SupportTier {
    if chip.chip_id.eq_ignore_ascii_case("stm32f103_md")
        && chip.target_script == "target/stm32f1x.cfg"
        && probe_kind == ProbeKind::StLink
        && backend == DeviceBackendKind::OpenOcd
    {
        SupportTier::Verified
    } else {
        SupportTier::Experimental
    }
}

/// Returns the built-in probe-agnostic `TargetChipSpec` catalog.
pub fn builtin_target_chips() -> Vec<TargetChipSpec> {
    vec![
        TargetChipSpec {
            chip_id: "stm32f103_md".into(),
            chip_name: "STM32F103C8Tx".into(),
            display_name: crate::tr!("core.flash.chip_stm32f103_md_name").to_owned(),
            family: Stm32FamilyKind::Stm32F1,
            target_script: "target/stm32f1x.cfg".into(),
            cpu_tap_name: "stm32f1x.cpu".into(),
            pyocd_target: Some("stm32f103c8".into()),
            memory_regions: vec![
                MemoryRegionSpec {
                    name: "FLASH".into(),
                    kind: MemoryRegionKind::Flash,
                    origin: 0x0800_0000,
                    capacity_bytes: Some(64 * 1024),
                },
                MemoryRegionSpec {
                    name: "SRAM".into(),
                    kind: MemoryRegionKind::Sram,
                    origin: 0x2000_0000,
                    capacity_bytes: Some(20 * 1024),
                },
            ],
            svd_source: None,
            openocd_native_flash_supported: true,
            pack_path: None,
            external_loader: None,
            transport: DebugTransport::Swd,
            adapter_speed_khz: None,
            expected_device_id: Some("0x410".into()),
            notes: crate::tr!("core.flash.profile_stm32f103_md_notes").into(),
        },
        TargetChipSpec {
            chip_id: "stm32f103_hd".into(),
            chip_name: "STM32F103RCTx".into(),
            display_name: crate::tr!("core.flash.chip_stm32f103_hd_name").to_owned(),
            family: Stm32FamilyKind::Stm32F1,
            target_script: "target/stm32f1x.cfg".into(),
            cpu_tap_name: "stm32f1x.cpu".into(),
            pyocd_target: Some("stm32f103rc".into()),
            memory_regions: vec![
                MemoryRegionSpec {
                    name: "FLASH".into(),
                    kind: MemoryRegionKind::Flash,
                    origin: 0x0800_0000,
                    capacity_bytes: Some(256 * 1024),
                },
                MemoryRegionSpec {
                    name: "SRAM".into(),
                    kind: MemoryRegionKind::Sram,
                    origin: 0x2000_0000,
                    capacity_bytes: Some(48 * 1024),
                },
            ],
            svd_source: None,
            openocd_native_flash_supported: true,
            pack_path: None,
            external_loader: None,
            transport: DebugTransport::Swd,
            adapter_speed_khz: None,
            expected_device_id: Some("0x414".into()),
            notes: String::new(),
        },
        TargetChipSpec {
            chip_id: "stm32f4x".into(),
            chip_name: "STM32F407VGTx".into(),
            display_name: crate::tr!("core.flash.chip_stm32f4x_name").to_owned(),
            family: Stm32FamilyKind::Stm32F4,
            target_script: "target/stm32f4x.cfg".into(),
            cpu_tap_name: "stm32f4x.cpu".into(),
            pyocd_target: Some("stm32f407vg".into()),
            memory_regions: Vec::new(),
            svd_source: None,
            openocd_native_flash_supported: true,
            pack_path: None,
            external_loader: None,
            transport: DebugTransport::Swd,
            adapter_speed_khz: None,
            expected_device_id: None,
            notes: crate::tr!("core.flash.profile_stm32f4x_notes").into(),
        },
        TargetChipSpec {
            chip_id: "stm32g4x".into(),
            chip_name: "STM32G431CBTx".into(),
            display_name: crate::tr!("core.flash.chip_stm32g4x_name").to_owned(),
            family: Stm32FamilyKind::Stm32G4,
            target_script: "target/stm32g4x.cfg".into(),
            cpu_tap_name: "stm32g4x.cpu".into(),
            pyocd_target: Some("stm32g431cb".into()),
            memory_regions: Vec::new(),
            svd_source: None,
            openocd_native_flash_supported: true,
            pack_path: None,
            external_loader: None,
            transport: DebugTransport::Swd,
            adapter_speed_khz: None,
            expected_device_id: None,
            notes: String::new(),
        },
        TargetChipSpec {
            chip_id: "stm32h7x".into(),
            chip_name: "STM32H743VITx".into(),
            display_name: crate::tr!("core.flash.chip_stm32h7x_name").to_owned(),
            family: Stm32FamilyKind::Stm32H7,
            target_script: "target/stm32h7x.cfg".into(),
            cpu_tap_name: "stm32h7x.cpu0".into(),
            pyocd_target: Some("stm32h743vi".into()),
            memory_regions: Vec::new(),
            svd_source: None,
            openocd_native_flash_supported: true,
            pack_path: None,
            external_loader: None,
            transport: DebugTransport::Swd,
            adapter_speed_khz: None,
            expected_device_id: None,
            notes: String::new(),
        },
    ]
}

/// Normalizes a CMSIS-Pack `<device Dname="...">` / `<variant Dvariant="...">` part identifier into
/// pyOCD's exact Pack target name (`pack_target.py`: lowercase, non-`[a-z0-9_]` mapped to `_`, no truncation).
pub fn normalize_pyocd_pack_target(part_or_target: &str) -> Option<String> {
    let trimmed = part_or_target.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
        return None;
    }
    if !trimmed.chars().any(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    let mut out = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch.to_ascii_lowercase());
        } else if matches!(ch, '-' | ' ' | '.' | '+' | '/') {
            out.push('_');
        } else {
            return None;
        }
    }
    (!out.is_empty()).then_some(out)
}

fn derive_stm32f103_exact_part_spec(trimmed: &str) -> Option<TargetChipSpec> {
    let upper = trimmed.to_ascii_uppercase();
    let suffix = upper.strip_prefix("STM32F103")?;
    let mut chars = suffix.chars();
    let pin_code = chars.next()?;
    let density_code = chars.next()?;
    if !pin_code.is_ascii_alphabetic() {
        return None;
    }

    // ST datasheets DS5319 (F103x8/xB), DS5405 (F103x4/x6), DS5792 (F103xC/xD/xE), DS5996 (F103xF/xG):
    let (flash_kib, sram_kib, dev_id): (u64, u64, &'static str) = match density_code {
        '4' => (16, 6, "0x412"),
        '6' => (32, 10, "0x412"),
        '8' => (64, 20, "0x410"),
        'B' => (128, 20, "0x410"),
        'C' => (256, 48, "0x414"),
        'D' => (384, 64, "0x414"),
        'E' => (512, 64, "0x414"),
        'F' => (768, 96, "0x430"),
        'G' => (1024, 96, "0x430"),
        _ => return None,
    };

    // Only STM32F103C8* maps to the hardware-verified `stm32f103_md` chip_id; all other densities
    // (including 128 KiB STM32F103CB* and 256 KiB STM32F103RC*) keep their distinct chip_id and
    // therefore evaluate honestly to `SupportTier::Experimental`.
    let is_verified_c8 = pin_code == 'C' && density_code == '8';
    let chip_id = if is_verified_c8 {
        "stm32f103_md".to_string()
    } else if trimmed.eq_ignore_ascii_case("STM32F103RCTx") {
        "stm32f103_hd".to_string()
    } else {
        trimmed.to_ascii_lowercase()
    };
    let display_name = if is_verified_c8 {
        let mut base = find_target_chip("stm32f103_md")?;
        base.chip_name = trimmed.to_string();
        base.pyocd_target = normalize_pyocd_pack_target(trimmed);
        return Some(base);
    } else if chip_id == "stm32f103_hd" {
        crate::tr!("core.flash.chip_stm32f103_hd_name").to_owned()
    } else {
        format!("{trimmed} ({flash_kib} KiB)")
    };

    Some(TargetChipSpec {
        chip_id,
        chip_name: trimmed.to_string(),
        display_name,
        family: Stm32FamilyKind::Stm32F1,
        target_script: "target/stm32f1x.cfg".into(),
        cpu_tap_name: "stm32f1x.cpu".into(),
        pyocd_target: normalize_pyocd_pack_target(trimmed),
        memory_regions: vec![
            MemoryRegionSpec {
                name: "FLASH".into(),
                kind: MemoryRegionKind::Flash,
                origin: 0x0800_0000,
                capacity_bytes: Some(flash_kib * 1024),
            },
            MemoryRegionSpec {
                name: "SRAM".into(),
                kind: MemoryRegionKind::Sram,
                origin: 0x2000_0000,
                capacity_bytes: Some(sram_kib * 1024),
            },
        ],
        svd_source: None,
        openocd_native_flash_supported: true,
        pack_path: None,
        external_loader: None,
        transport: DebugTransport::Swd,
        adapter_speed_khz: None,
        expected_device_id: Some(dev_id.into()),
        notes: String::new(),
    })
}

/// Resolves a `TargetChipSpec` by `chip_id`, `chip_name`, legacy `DeviceProfile` ID, or STM32 part number.
pub fn find_target_chip(id_or_part: &str) -> Option<TargetChipSpec> {
    let trimmed = id_or_part.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized_id = trimmed
        .strip_suffix("_stlink")
        .or_else(|| trimmed.strip_suffix("_cmsis_dap"))
        .or_else(|| trimmed.strip_suffix("-stlink"))
        .or_else(|| trimmed.strip_suffix("-cmsis-dap"))
        .unwrap_or(trimmed);

    for chip in builtin_target_chips() {
        if chip.chip_id.eq_ignore_ascii_case(normalized_id) {
            return Some(chip);
        }
    }

    if let Some(f103_exact) = derive_stm32f103_exact_part_spec(trimmed) {
        return Some(f103_exact);
    }

    for mut chip in builtin_target_chips() {
        if chip.chip_name.eq_ignore_ascii_case(trimmed) {
            chip.pyocd_target = normalize_pyocd_pack_target(trimmed).or(chip.pyocd_target);
            return Some(chip);
        }
    }

    if let Some(family) = Stm32FamilyKind::from_chip_name(trimmed) {
        let target_script = family.openocd_target_script()?.to_string();
        let cpu_tap_name = family.default_cpu_tap_name()?.to_string();
        return Some(TargetChipSpec {
            chip_id: trimmed.to_ascii_lowercase(),
            chip_name: trimmed.to_string(),
            display_name: trimmed.to_string(),
            family,
            target_script,
            cpu_tap_name,
            pyocd_target: normalize_pyocd_pack_target(trimmed),
            memory_regions: Vec::new(),
            svd_source: None,
            openocd_native_flash_supported: true,
            pack_path: None,
            external_loader: None,
            transport: DebugTransport::Swd,
            adapter_speed_khz: None,
            expected_device_id: None,
            notes: String::new(),
        });
    }

    // STM32 series without built-in OpenOCD scripts in `Stm32FamilyKind` (e.g. STM32U575ZITx,
    // STM32H563ZITx, STM32C031C6Tx, STM32WB55RGVx, STM32WL55JCIx): create a Pack-routable spec
    // with `openocd_native_flash_supported = false` and exact pyOCD Pack target name.
    let upper = trimmed.to_ascii_uppercase();
    if let Some(rest) = upper.strip_prefix("STM32")
        && rest.len() >= 4
        && rest.chars().take(2).any(|c| c.is_ascii_alphabetic())
        && rest.chars().any(|c| c.is_ascii_digit())
    {
        let chip = generic_tool_target(trimmed, None, None);
        chip.pyocd_target.as_ref()?;
        return Some(chip);
    }

    None
}

/// Resolves a project `[device]` configuration into a `TargetChipSpec`, decoupling CMSIS-Pack
/// (`.pack` / `.FLM`) target resolution from built-in OpenOCD script resolution (§5.1 / P2-1).
pub fn resolve_target_chip_with_assets(
    id_or_part: &str,
    pack_path: Option<PathBuf>,
    external_loader: Option<PathBuf>,
) -> Option<TargetChipSpec> {
    let trimmed = id_or_part.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized_id = trimmed
        .strip_suffix("_stlink")
        .or_else(|| trimmed.strip_suffix("_cmsis_dap"))
        .or_else(|| trimmed.strip_suffix("-stlink"))
        .or_else(|| trimmed.strip_suffix("-cmsis-dap"))
        .unwrap_or(trimmed);

    if let Some(mut chip) = find_target_chip(trimmed) {
        if pack_path.is_some() {
            let exact_source = if chip.chip_id.eq_ignore_ascii_case(normalized_id) {
                chip.chip_name.as_str()
            } else {
                trimmed
            };
            if let Some(exact_target) = normalize_pyocd_pack_target(exact_source) {
                chip.pyocd_target = Some(exact_target);
            }
        }
        chip.pack_path = pack_path;
        chip.external_loader = external_loader;
        return Some(chip);
    }

    pack_path.as_ref()?;
    let chip = generic_tool_target(trimmed, pack_path, external_loader);
    chip.pyocd_target.as_ref()?;
    Some(chip)
}

fn generic_tool_target(
    name: &str,
    pack_path: Option<PathBuf>,
    external_loader: Option<PathBuf>,
) -> TargetChipSpec {
    TargetChipSpec {
        chip_id: name.to_ascii_lowercase(),
        chip_name: name.to_owned(),
        display_name: name.to_owned(),
        family: Stm32FamilyKind::Custom,
        target_script: String::new(),
        cpu_tap_name: String::new(),
        pyocd_target: normalize_pyocd_pack_target(name),
        memory_regions: Vec::new(),
        svd_source: None,
        openocd_native_flash_supported: false,
        pack_path,
        external_loader,
        transport: DebugTransport::Swd,
        adapter_speed_khz: None,
        expected_device_id: None,
        notes: String::new(),
    }
}

/// Only allow a target script name, never a path outside the installation or a Tcl expression.
pub fn is_openocd_target_script(script: &str) -> bool {
    script
        .strip_prefix("target/")
        .and_then(|s| s.strip_suffix(".cfg"))
        .is_some_and(|stem| {
            stem.split('/').all(|component| {
                !component.is_empty()
                    && !component.starts_with('.')
                    && component
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '+'))
            })
        })
}

/// Recognize an exact OpenOCD target, or the longest matching STM32 family script
/// (e.g. stm32wbax before stm32wbx). Other parts need an explicit script or a pyOCD target.
fn installed_target<'a>(name: &str, scripts: &'a [String]) -> Option<&'a str> {
    let lower = name.to_ascii_lowercase();
    scripts
        .iter()
        .filter_map(|script| {
            let stem = script.rsplit('/').next()?.strip_suffix(".cfg")?;
            if stem.eq_ignore_ascii_case(&lower) {
                return Some((usize::MAX, script.as_str()));
            }
            let family = stem.strip_suffix('x').unwrap_or(stem);
            (family.starts_with("stm32") && family.len() >= 7 && lower.starts_with(family))
                .then_some((family.len(), script.as_str()))
        })
        .max_by_key(|(score, _)| *score)
        .map(|(_, script)| script)
}

/// A live STM32 reading identifies a script and flash extent, not an exact
/// package, RAM size, pyOCD part number or hardware verification tier.
pub fn target_from_stm32_reading(
    device_id: &str,
    name: Option<&str>,
    flash_kib: u32,
) -> Option<TargetChipSpec> {
    let id = parse_stm32_dev_id(device_id)?;
    let reported = name.and_then(extract_stm32_family_from_text);
    let family = match (id, flash_kib) {
        (0x412, 16 | 32) | (0x410, 64 | 128) | (0x414, 256 | 384 | 512) | (0x430, 768 | 1024) => {
            Stm32FamilyKind::Stm32F1
        }
        (0x412 | 0x410 | 0x414 | 0x430 | 0 | 0xfff, _) | (_, 0) => return None,
        _ => reported?,
    };
    if reported.is_some_and(|other| other != family) {
        return None;
    }
    let script = family.openocd_target_script()?;
    let stem = script.strip_prefix("target/")?.strip_suffix(".cfg")?;
    let mut chip = generic_tool_target(&stem.to_ascii_uppercase(), None, None);
    chip.family = family;
    chip.set_openocd_target(script);
    chip.cpu_tap_name = family.default_cpu_tap_name()?.into();
    chip.pyocd_target = None;
    chip.expected_device_id = Some(format!("0x{id:03x}"));
    chip.memory_regions.push(MemoryRegionSpec {
        name: "FLASH".into(),
        kind: MemoryRegionKind::Flash,
        origin: 0x0800_0000,
        capacity_bytes: Some(u64::from(flash_kib) * 1024),
    });
    Some(chip)
}

/// Resolve the part independently from the installed backend. Keep the memory map and
/// expected device ID of known parts even when the user chooses a different target script.
pub fn resolve_toolchain_target(
    id_or_part: &str,
    pack_path: Option<PathBuf>,
    external_loader: Option<PathBuf>,
    target_override: Option<&str>,
    scripts: &[String],
) -> Option<TargetChipSpec> {
    let name = id_or_part.trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        return None;
    }
    let mut chip = resolve_target_chip_with_assets(name, pack_path, external_loader.clone())
        // OpenOCD script names and pyOCD target names have different character sets.
        .unwrap_or_else(|| generic_tool_target(name, None, external_loader));
    let script = target_override.or_else(|| {
        if chip.target_script.is_empty() && chip.pack_path.is_none() {
            installed_target(name, scripts)
        } else {
            None
        }
    });
    if let Some(script) = script {
        if !is_openocd_target_script(script) {
            return None;
        }
        chip.set_openocd_target(script);
    } else if chip.target_script.is_empty() && chip.pyocd_target.is_none() {
        return None;
    }
    Some(chip)
}

/// Read-only helper extracting `Mcu.UserName` or `Mcu.Name` from an STM32CubeMX `.ioc` file.
pub fn infer_chip_name_from_cube_ioc(ioc_text: &str) -> Option<String> {
    let mut fallback = None;
    for raw_line in ioc_text.lines() {
        let line = raw_line.trim();
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if let Some(val) = line.strip_prefix("Mcu.UserName=") {
            let clean = val.trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
        if let Some(val) = line.strip_prefix("Mcu.Name=") {
            let clean = val.trim();
            if !clean.is_empty() {
                fallback = Some(clean.to_string());
            }
        }
    }
    fallback
}

/// Summary of validating multi-region `PT_LOAD` segments against a `TargetChipSpec` (§5.2).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MultiSegmentValidation {
    pub internal_flash_segments: usize,
    pub ram_load_segments: usize,
    pub external_memory_segments: usize,
    pub total_load_bytes: u64,
    pub errors: Vec<String>,
}

impl MultiSegmentValidation {
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }
}

/// Returns whether `backend` is capable of programming external memory segments (`0x6000_0000..0xA000_0000`)
/// given the assets configured on `chip`.
pub fn backend_supports_external_memory(chip: &TargetChipSpec, backend: DeviceBackendKind) -> bool {
    match backend {
        DeviceBackendKind::CubeProgrammerCli => chip.external_loader.is_some(),
        DeviceBackendKind::PyOcdPack => chip.pack_path.is_some(),
        DeviceBackendKind::OpenOcd => chip
            .memory_regions
            .iter()
            .any(|r| r.kind == MemoryRegionKind::ExternalFlash && r.size_bytes() > 0),
    }
}

/// Checks loadable `PT_LOAD` segments (`file_size > 0`) against declared Flash regions and the
/// specific `backend`'s external memory programming capability.
pub fn validate_load_segments_for_backend(
    chip: &TargetChipSpec,
    backend: DeviceBackendKind,
    segments: &[ElfLoadSegment],
) -> MultiSegmentValidation {
    let mut out = MultiSegmentValidation::default();
    let flash_regions: Vec<&MemoryRegionSpec> = chip
        .memory_regions
        .iter()
        .filter(|r| r.kind == MemoryRegionKind::Flash && r.size_bytes() > 0)
        .collect();

    for seg in segments.iter().filter(|s| s.has_loadable_bytes()) {
        out.total_load_bytes = out.total_load_bytes.saturating_add(seg.file_size);
        let addr = seg.paddr;
        if (0x0800_0000..0x1000_0000).contains(&addr) {
            out.internal_flash_segments += 1;
            if !flash_regions.is_empty()
                && !flash_regions
                    .iter()
                    .any(|r| r.contains_range(seg.paddr, seg.file_size))
            {
                let first = flash_regions[0];
                out.errors.push(crate::tr!(
                    "core.flash.err_segment_flash_overflow",
                    index = seg.index,
                    start = seg.paddr,
                    end = seg.load_end_address(),
                    size = seg.file_size,
                    region = first.name,
                    reg_start = first.base_address(),
                    reg_end = first.end_address()
                ));
            }
        } else if (0x6000_0000..0xA000_0000).contains(&addr) {
            out.external_memory_segments += 1;
            if !backend_supports_external_memory(chip, backend) {
                let err = if chip.external_loader.is_none() && chip.pack_path.is_none() {
                    crate::tr!(
                        "core.flash.err_segment_external_without_loader",
                        index = seg.index,
                        start = seg.paddr,
                        size = seg.file_size
                    )
                } else {
                    crate::tr!(
                        "core.flash.err_segment_external_unsupported_by_backend",
                        index = seg.index,
                        start = seg.paddr,
                        size = seg.file_size,
                        backend = backend.label()
                    )
                };
                out.errors.push(err);
            }
        } else {
            out.ram_load_segments += 1;
        }
    }
    out
}

/// Validates an artifact's loadable segments / separate image destination against `chip` and `backend`
/// prior to any Flash or Debug Launch write operation.
pub fn validate_artifact_for_write_backend(
    chip: &TargetChipSpec,
    backend: DeviceBackendKind,
    artifact: &BuildArtifact,
) -> Result<(), String> {
    let img = artifact.program_image_ref();
    if img.format == ProgramImageFormat::RawBin
        && let Some(addr) = img.base_address
        && img.byte_len > 0
    {
        let synthetic = [ElfLoadSegment {
            index: 0,
            file_offset: 0,
            vaddr: addr,
            paddr: addr,
            file_size: img.byte_len,
            mem_size: img.byte_len,
            flags: 5,
        }];
        let check = validate_load_segments_for_backend(chip, backend, &synthetic);
        if !check.is_ok() {
            return Err(check.errors.join("; "));
        }
    }
    if (img.format == ProgramImageFormat::Elf || !img.is_separate_from_symbols)
        && !artifact.load_segments.is_empty()
    {
        let check = validate_load_segments_for_backend(chip, backend, &artifact.load_segments);
        if !check.is_ok() {
            return Err(check.errors.join("; "));
        }
    }
    Ok(())
}

/// Checks loadable `PT_LOAD` segments (`file_size > 0`) against declared Flash regions and external memory ranges.
pub fn validate_load_segments_for_chip(
    chip: &TargetChipSpec,
    segments: &[ElfLoadSegment],
) -> MultiSegmentValidation {
    let implied_backend = if chip.external_loader.is_some() {
        DeviceBackendKind::CubeProgrammerCli
    } else if chip.pack_path.is_some() {
        DeviceBackendKind::PyOcdPack
    } else {
        DeviceBackendKind::OpenOcd
    };
    validate_load_segments_for_backend(chip, implied_backend, segments)
}

/// Declarative board/MCU + probe profile referenced by `[device].profile` in `.pinara/project.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceProfile {
    pub id: String,
    pub display_name: String,
    pub support_tier: SupportTier,
    pub mcu_family: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_size_kib: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ram_size_kib: Option<u32>,
    pub probe_kind: ProbeKind,
    pub interface_script: String,
    pub transport: DebugTransport,
    pub target_script: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_speed_khz: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_device_id: Option<String>,
    #[serde(default)]
    pub notes: String,
}

impl DeviceProfile {
    pub fn validate(&self) -> Result<(), PinaraError> {
        if self.id.trim().is_empty() {
            return Err(PinaraError::InvalidState(
                crate::tr!("core.flash.err_profile_id_empty").to_string(),
            ));
        }
        if self.interface_script.trim().is_empty() {
            return Err(PinaraError::InvalidState(crate::tr!(
                "core.flash.err_profile_interface_empty",
                id = self.id
            )));
        }
        if self.target_script.trim().is_empty() {
            return Err(PinaraError::InvalidState(crate::tr!(
                "core.flash.err_profile_target_empty",
                id = self.id
            )));
        }
        for (field, val) in [
            ("interface_script", self.interface_script.as_str()),
            ("target_script", self.target_script.as_str()),
        ] {
            if val.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
                return Err(PinaraError::InvalidState(crate::tr!(
                    "core.flash.err_profile_control_char",
                    id = self.id,
                    field = field
                )));
            }
        }
        if matches!(self.adapter_speed_khz, Some(0)) {
            return Err(PinaraError::InvalidState(crate::tr!(
                "core.flash.err_profile_speed_zero",
                id = self.id
            )));
        }
        Ok(())
    }

    pub fn to_target_chip_spec(&self) -> TargetChipSpec {
        let family = Stm32FamilyKind::from_target_script(&self.target_script);
        if let Some(mut chip) = find_target_chip(&self.id) {
            chip.set_openocd_target(&self.target_script);
            chip.transport = self.transport;
            if self.adapter_speed_khz.is_some() {
                chip.adapter_speed_khz = self.adapter_speed_khz;
            }
            if let Some(flash_kib) = self.flash_size_kib {
                let bytes = u64::from(flash_kib) * 1024;
                if let Some(reg) = chip
                    .memory_regions
                    .iter_mut()
                    .find(|r| r.kind == MemoryRegionKind::Flash)
                {
                    reg.capacity_bytes = Some(bytes);
                } else {
                    chip.memory_regions.push(MemoryRegionSpec {
                        name: "FLASH".into(),
                        kind: MemoryRegionKind::Flash,
                        origin: 0x0800_0000,
                        capacity_bytes: Some(bytes),
                    });
                }
            }
            if let Some(ram_kib) = self.ram_size_kib {
                let bytes = u64::from(ram_kib) * 1024;
                if let Some(reg) = chip
                    .memory_regions
                    .iter_mut()
                    .find(|r| r.kind == MemoryRegionKind::Sram)
                {
                    reg.capacity_bytes = Some(bytes);
                } else {
                    chip.memory_regions.push(MemoryRegionSpec {
                        name: "SRAM".into(),
                        kind: MemoryRegionKind::Sram,
                        origin: family.default_sram_base(),
                        capacity_bytes: Some(bytes),
                    });
                }
            }
            if self.expected_device_id.is_some() {
                chip.expected_device_id = self.expected_device_id.clone();
            }
            if self.support_tier == SupportTier::Experimental
                && chip.chip_id.eq_ignore_ascii_case("stm32f103_md")
                && self.probe_kind == ProbeKind::StLink
            {
                chip.chip_id = self.id.clone();
            }
            return chip;
        }
        let cpu_tap_name = family
            .default_cpu_tap_name()
            .unwrap_or_default()
            .to_string();
        let mut memory_regions = Vec::new();
        if let Some(flash_kib) = self.flash_size_kib {
            memory_regions.push(MemoryRegionSpec {
                name: "FLASH".into(),
                kind: MemoryRegionKind::Flash,
                origin: 0x0800_0000,
                capacity_bytes: Some(u64::from(flash_kib) * 1024),
            });
        }
        if let Some(ram_kib) = self.ram_size_kib {
            memory_regions.push(MemoryRegionSpec {
                name: "SRAM".into(),
                kind: MemoryRegionKind::Sram,
                origin: family.default_sram_base(),
                capacity_bytes: Some(u64::from(ram_kib) * 1024),
            });
        }
        TargetChipSpec {
            chip_id: self.id.clone(),
            chip_name: self.mcu_family.clone(),
            display_name: self.display_name.clone(),
            family,
            target_script: self.target_script.clone(),
            cpu_tap_name,
            pyocd_target: None,
            memory_regions,
            svd_source: None,
            openocd_native_flash_supported: !self.target_script.trim().is_empty(),
            pack_path: None,
            external_loader: None,
            transport: self.transport,
            adapter_speed_khz: self.adapter_speed_khz,
            expected_device_id: self.expected_device_id.clone(),
            notes: self.notes.clone(),
        }
    }
}

/// Returns the built-in Pinara device/probe profile catalog.
///
/// Only profiles verified on real hardware carry `SupportTier::Verified`.
pub fn builtin_device_profiles() -> Vec<DeviceProfile> {
    let mut profiles = Vec::new();
    for (board, chip, family, target) in [
        (
            "stm32f103_md",
            "STM32F103 (64 KiB)",
            "STM32F101/F102/F103 Medium-density (Cortex-M3)",
            "target/stm32f1x.cfg",
        ),
        (
            "stm32f4x",
            "STM32F4xx",
            "STM32F4xx (Cortex-M4)",
            "target/stm32f4x.cfg",
        ),
        (
            "stm32g4x",
            "STM32G4xx",
            "STM32G4xx (Cortex-M4)",
            "target/stm32g4x.cfg",
        ),
        (
            "stm32h7x",
            "STM32H7xx (CM7)",
            "STM32H7xx (Cortex-M7)",
            "target/stm32h7x.cfg",
        ),
    ] {
        for (adapter, probe_kind) in [
            ("stlink", ProbeKind::StLink),
            ("cmsis_dap", ProbeKind::CmsisDap),
        ] {
            let id = format!("{board}_{adapter}");
            let (display_name, support_tier, notes) = match id.as_str() {
                VerifiedProfileIds::STM32F103_MD_STLINK => (
                    crate::tr!("core.flash.profile_stm32f103_md_name").to_owned(),
                    SupportTier::Verified,
                    crate::tr!("core.flash.profile_stm32f103_md_notes"),
                ),
                VerifiedProfileIds::STM32F4X_STLINK_EXPERIMENTAL => (
                    crate::tr!("core.flash.profile_stm32f4x_name").to_owned(),
                    SupportTier::Experimental,
                    crate::tr!("core.flash.profile_stm32f4x_notes"),
                ),
                _ => (
                    format!("{chip} + {}", probe_kind.label()),
                    SupportTier::Experimental,
                    "",
                ),
            };
            let medium_density = board == "stm32f103_md";
            profiles.push(DeviceProfile {
                id,
                display_name,
                support_tier,
                mcu_family: family.into(),
                flash_size_kib: medium_density.then_some(64),
                ram_size_kib: medium_density.then_some(20),
                probe_kind,
                interface_script: probe_kind
                    .default_interface_script()
                    .expect("built-in probe")
                    .into(),
                transport: DebugTransport::Swd,
                target_script: target.into(),
                adapter_speed_khz: None,
                expected_device_id: medium_density.then(|| "0x410".into()),
                notes: notes.into(),
            });
        }
    }
    profiles
}

/// Looks up a built-in profile by ID (ASCII case-insensitive).
pub fn find_device_profile(id: &str) -> Option<DeviceProfile> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return None;
    }
    builtin_device_profiles()
        .into_iter()
        .find(|profile| profile.id.eq_ignore_ascii_case(trimmed))
}

/// Case-insensitive comparison key for a physical probe used by `DeviceLockRegistry` and `.pinara/local.toml` (§5.1).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProbeMatchKey {
    pub probe_kind: ProbeKind,
    pub serial_lower: Option<String>,
}

/// Local probe selection. Remembered serials belong to `.pinara/local.toml` or user settings.
///
/// `raw_serial` preserves the exact USB string descriptor casing (crucial for DAPLink `adapter serial`),
/// while `match_key()` normalizes casing for lock conflict detection and persisted local matching (§5.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeSelector {
    pub probe_kind: ProbeKind,
    #[serde(default, alias = "serial", skip_serializing_if = "Option::is_none")]
    pub raw_serial: Option<String>,
}

impl ProbeSelector {
    pub fn any(probe_kind: ProbeKind) -> Self {
        Self {
            probe_kind,
            raw_serial: None,
        }
    }

    pub fn with_serial(probe_kind: ProbeKind, serial: impl Into<String>) -> Self {
        let serial = serial.into();
        let cleaned = if probe_kind == ProbeKind::CmsisDap {
            serial
        } else {
            serial.trim().to_owned()
        };
        Self {
            probe_kind,
            raw_serial: (!cleaned.trim().is_empty()).then_some(cleaned),
        }
    }

    /// Exact USB serial string passed verbatim to OpenOCD `adapter serial`, `pyocd -u`, or `STM32_Programmer_CLI sn=`.
    /// Never uppercases or mutates mixed-case DAPLink/ST-LINK serials (§5.1 / §7.1 Redline 6).
    pub fn raw_serial_str(&self) -> Option<&str> {
        let s = self.raw_serial.as_deref()?;
        (!s.trim().is_empty()).then_some(s)
    }

    /// Preserves original serial casing for backend command arguments (alias kept for engine callers).
    pub fn normalized_serial(&self) -> Option<String> {
        self.raw_serial_str().map(str::to_owned)
    }

    /// Case-insensitive comparison key for `DeviceLockRegistry` and `.pinara/local.toml` recall.
    pub fn match_key(&self) -> ProbeMatchKey {
        ProbeMatchKey {
            probe_kind: self.probe_kind,
            serial_lower: self.raw_serial_str().map(|s| s.trim().to_ascii_lowercase()),
        }
    }

    pub fn display_label(&self) -> String {
        match self.raw_serial_str() {
            Some(serial) => format!("{} (SN: {serial})", self.probe_kind.label()),
            None => crate::tr!(
                "core.flash.probe_default_label",
                probe = self.probe_kind.label()
            ),
        }
    }

    pub fn validate(&self) -> Result<(), PinaraError> {
        if let Some(serial) = &self.raw_serial
            && serial.chars().any(|c| matches!(c, '\0' | '\r' | '\n'))
        {
            return Err(PinaraError::InvalidState(
                crate::tr!("core.flash.err_probe_serial_control_char").to_string(),
            ));
        }
        Ok(())
    }
}

/// Composite USB interface role observed on a debug probe (§5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeUsbInterfaceKind {
    HidV1,
    WinUsbBulkV2,
    VendorStLink,
    CdcSerial,
    MassStorage,
}

/// Deduplicated physical USB debug probe discovered without sending any SWD/JTAG commands (§5.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectedProbe {
    pub selector: ProbeSelector,
    pub vendor_id: u16,
    pub product_id: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usb_topology_key: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interfaces: Vec<ProbeUsbInterfaceKind>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub associated_com_ports: Vec<String>,
}

impl ConnectedProbe {
    pub fn display_label(&self) -> String {
        let base = match (
            self.product_name
                .as_deref()
                .filter(|s| !s.trim().is_empty()),
            self.selector.raw_serial_str(),
        ) {
            (Some(prod), Some(sn)) => format!("{prod} (SN: {sn})"),
            (Some(prod), None) => prod.to_string(),
            (None, _) => self.selector.display_label(),
        };
        if self.associated_com_ports.is_empty() {
            base
        } else {
            format!(
                "{base}{}",
                crate::tr!(
                    "devices.flash.probe_composite_ports_suffix",
                    ports = self.associated_com_ports.join("/")
                )
            )
        }
    }
}

/// Probe identity recorded in a `FlashRecord` (combining requested selector and observed OpenOCD telemetry).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeIdentity {
    pub probe_kind: ProbeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_serial: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vid_pid: Option<String>,
}

/// Operation class sharing the per-probe device mutual-exclusion registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceOperationKind {
    ProbeCheck,
    Flash,
    Debug,
    Maintenance,
}

impl DeviceOperationKind {
    pub fn label(self) -> &'static str {
        match self {
            DeviceOperationKind::ProbeCheck => crate::tr!("core.flash.op_probe_check"),
            DeviceOperationKind::Flash => crate::tr!("core.flash.op_flash"),
            DeviceOperationKind::Debug => crate::tr!("core.flash.op_debug"),
            DeviceOperationKind::Maintenance => crate::tr!("core.flash.op_maintenance"),
        }
    }
}

/// Resolved execution route returned by `DeviceBackendRouter` (§5.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceOperationRoute {
    pub chip: TargetChipSpec,
    pub probe: ProbeSelector,
    pub backend: DeviceBackendKind,
    pub support_tier: SupportTier,
    pub device_profile: DeviceProfile,
}

/// Pure, deterministic device backend router implementing Development Plan v0.2 §5.1.
///
/// Never falls back silently across backends mid-write or mid-verify.
pub struct DeviceBackendRouter;

impl DeviceBackendRouter {
    pub fn route(
        chip: &TargetChipSpec,
        probe: &ProbeSelector,
        operation: DeviceOperationKind,
        preference: DeviceBackendPreference,
    ) -> Result<DeviceOperationRoute, PinaraError> {
        chip.validate()?;
        probe.validate()?;

        let backend = match operation {
            DeviceOperationKind::Maintenance => {
                if probe.probe_kind != ProbeKind::StLink {
                    return Err(PinaraError::InvalidState(crate::tr!(
                        "core.flash.err_cube_requires_stlink",
                        probe = probe.probe_kind.label()
                    )));
                }
                DeviceBackendKind::CubeProgrammerCli
            }
            DeviceOperationKind::Debug => match preference {
                DeviceBackendPreference::CubeProgrammerCli => {
                    return Err(PinaraError::InvalidState(
                        crate::tr!("core.flash.err_cube_no_gdb_server").to_string(),
                    ));
                }
                DeviceBackendPreference::OpenOcd => {
                    if chip.target_script.trim().is_empty() {
                        return Err(PinaraError::InvalidState(crate::tr!(
                            "core.flash.err_openocd_missing_target_script",
                            chip = chip.display_name
                        )));
                    }
                    DeviceBackendKind::OpenOcd
                }
                DeviceBackendPreference::PyOcdPack => {
                    if chip.pyocd_target.as_deref().unwrap_or("").trim().is_empty() {
                        return Err(PinaraError::InvalidState(crate::tr!(
                            "core.flash.err_pyocd_missing_target",
                            chip = chip.display_name
                        )));
                    }
                    DeviceBackendKind::PyOcdPack
                }
                DeviceBackendPreference::Auto => {
                    if chip.openocd_native_flash_supported && !chip.target_script.trim().is_empty()
                    {
                        DeviceBackendKind::OpenOcd
                    } else if !chip.pyocd_target.as_deref().unwrap_or("").trim().is_empty() {
                        DeviceBackendKind::PyOcdPack
                    } else {
                        return Err(PinaraError::InvalidState(crate::tr!(
                            "core.flash.err_openocd_missing_target_script",
                            chip = chip.display_name
                        )));
                    }
                }
            },
            DeviceOperationKind::Flash | DeviceOperationKind::ProbeCheck => match preference {
                DeviceBackendPreference::CubeProgrammerCli => {
                    if probe.probe_kind != ProbeKind::StLink {
                        return Err(PinaraError::InvalidState(crate::tr!(
                            "core.flash.err_cube_requires_stlink",
                            probe = probe.probe_kind.label()
                        )));
                    }
                    DeviceBackendKind::CubeProgrammerCli
                }
                DeviceBackendPreference::OpenOcd => {
                    if chip.target_script.trim().is_empty() {
                        return Err(PinaraError::InvalidState(crate::tr!(
                            "core.flash.err_openocd_missing_target_script",
                            chip = chip.display_name
                        )));
                    }
                    DeviceBackendKind::OpenOcd
                }
                DeviceBackendPreference::PyOcdPack => {
                    if chip.pyocd_target.as_deref().unwrap_or("").trim().is_empty() {
                        return Err(PinaraError::InvalidState(crate::tr!(
                            "core.flash.err_pyocd_missing_target",
                            chip = chip.display_name
                        )));
                    }
                    DeviceBackendKind::PyOcdPack
                }
                DeviceBackendPreference::Auto => {
                    if operation == DeviceOperationKind::Flash && chip.external_loader.is_some() {
                        if probe.probe_kind != ProbeKind::StLink {
                            return Err(PinaraError::InvalidState(
                                crate::tr!("core.flash.err_external_loader_requires_stlink")
                                    .to_string(),
                            ));
                        }
                        DeviceBackendKind::CubeProgrammerCli
                    } else if chip.openocd_native_flash_supported
                        && !chip.target_script.trim().is_empty()
                    {
                        DeviceBackendKind::OpenOcd
                    } else if !chip.pyocd_target.as_deref().unwrap_or("").trim().is_empty() {
                        DeviceBackendKind::PyOcdPack
                    } else {
                        return Err(PinaraError::InvalidState(crate::tr!(
                            "core.flash.err_openocd_missing_target_script",
                            chip = chip.display_name
                        )));
                    }
                }
            },
        };

        let support_tier = chip.support_tier_for(probe.probe_kind, backend);
        let device_profile = chip.to_device_profile(probe.probe_kind, backend);
        Ok(DeviceOperationRoute {
            chip: chip.clone(),
            probe: probe.clone(),
            backend,
            support_tier,
            device_profile,
        })
    }
}

/// User-configurable flash workflow options (matching `[flash]` in `.pinara/project.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlashOptions {
    pub verify: bool,
    pub reset_and_run: bool,
    /// When false (default), refuse to flash an artifact whose sources changed mid-build.
    pub allow_modified_during_build: bool,
    /// Wall-clock timeout in seconds for the OpenOCD subprocess.
    pub timeout_secs: u64,
}

impl Default for FlashOptions {
    fn default() -> Self {
        Self {
            verify: true,
            reset_and_run: true,
            allow_modified_during_build: false,
            timeout_secs: DEFAULT_FLASH_TIMEOUT_SECS,
        }
    }
}

/// Lifecycle stage of a flash pipeline execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlashStage {
    VerifyingArtifact,
    AcquiringDevice,
    ConnectingProbe,
    Programming,
    VerifyingFlash,
    ResettingTarget,
    RecordingResult,
    Finished,
}

impl FlashStage {
    pub fn label(self) -> &'static str {
        match self {
            FlashStage::VerifyingArtifact => crate::tr!("core.flash.stage_verifying_artifact"),
            FlashStage::AcquiringDevice => crate::tr!("core.flash.stage_acquiring_device"),
            FlashStage::ConnectingProbe => crate::tr!("core.flash.stage_connecting_probe"),
            FlashStage::Programming => crate::tr!("core.flash.stage_programming"),
            FlashStage::VerifyingFlash => crate::tr!("core.flash.stage_verifying_flash"),
            FlashStage::ResettingTarget => crate::tr!("core.flash.stage_resetting_target"),
            FlashStage::RecordingResult => crate::tr!("core.flash.stage_recording_result"),
            FlashStage::Finished => crate::tr!("core.flash.stage_finished"),
        }
    }
}

/// Overall result of a flash invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlashStatus {
    Succeeded,
    Failed,
    Cancelled,
    TimedOut,
}

/// Per-step result persisted inside `FlashRecord` (programming, verification, reset).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlashStepOutcome {
    Succeeded,
    Failed,
    Skipped,
    NotAttempted,
}

/// Structured failure taxonomy required by Development Plan §9.3.
///
/// Unrecognized failures map to `Unknown` so the UI displays raw backend logs without
/// guessing destructive recovery actions (such as chip unlock or mass erase).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlashFailureKind {
    ArtifactIntegrityMismatch,
    ProbeNotFound,
    ProbeBusy,
    UsbDriverError,
    SwdConnectionFailed,
    TargetPowerOrConfigMismatch,
    FlashAlgorithmOrTargetMismatch,
    ProgramWriteFailed,
    VerifyFailed,
    ResetFailed,
    Cancelled,
    TimedOut,
    Unknown,
}

impl FlashFailureKind {
    pub fn label(self) -> &'static str {
        match self {
            FlashFailureKind::ArtifactIntegrityMismatch => {
                crate::tr!("core.flash.failure_artifact_integrity_mismatch")
            }
            FlashFailureKind::ProbeNotFound => crate::tr!("core.flash.failure_probe_not_found"),
            FlashFailureKind::ProbeBusy => crate::tr!("core.flash.failure_probe_busy"),
            FlashFailureKind::UsbDriverError => crate::tr!("core.flash.failure_usb_driver_error"),
            FlashFailureKind::SwdConnectionFailed => {
                crate::tr!("core.flash.failure_swd_connection_failed")
            }
            FlashFailureKind::TargetPowerOrConfigMismatch => {
                crate::tr!("core.flash.failure_target_power_or_config_mismatch")
            }
            FlashFailureKind::FlashAlgorithmOrTargetMismatch => {
                crate::tr!("core.flash.failure_flash_algorithm_or_target_mismatch")
            }
            FlashFailureKind::ProgramWriteFailed => {
                crate::tr!("core.flash.failure_program_write_failed")
            }
            FlashFailureKind::VerifyFailed => crate::tr!("core.flash.failure_verify_failed"),
            FlashFailureKind::ResetFailed => crate::tr!("core.flash.failure_reset_failed"),
            FlashFailureKind::Cancelled => crate::tr!("core.flash.failure_cancelled"),
            FlashFailureKind::TimedOut => crate::tr!("core.flash.failure_timed_out"),
            FlashFailureKind::Unknown => crate::tr!("core.flash.failure_unknown"),
        }
    }
}

/// Ready-to-execute OpenOCD command plan generated by pure logic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenOcdCommandPlan {
    pub args: Vec<String>,
    pub normalized_elf_path: Option<String>,
}

/// Coordinated symbol-ELF + programming-image plan for GDB/MI3 + OpenOCD debug launch (`D2-02`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenOcdDebugFlashPlan {
    /// Normalized symbol ELF/AXF path loaded into GDB (`-file-exec-and-symbols`).
    pub symbol_elf_path: String,
    /// Normalized image path actually programmed and verified on target Flash.
    pub write_image_path: String,
    /// OpenOCD `flash write_image erase "<path>" <offset> <elf|ihex|bin>` command executed via GDB `monitor`
    /// so both unbound ELF/AXF (including Keil `.sct` multi-load-region AXF) and bound `.bin`/`.hex`/`.elf`
    /// images are programmed by OpenOCD `PT_LOAD`/image rules identically to standalone Flash (`D2-02`).
    pub monitor_write_command: Option<String>,
    /// OpenOCD `verify_image "<path>" <offset> <elf|ihex|bin>` command executed via GDB `monitor`.
    pub monitor_verify_command: String,
}

/// Shared OpenOCD explicit `(offset_literal, image_type)` builder used identically by standalone `program`
/// and GDB `monitor flash write_image erase` / `monitor verify_image` (`D2-02`).
pub fn openocd_image_offset_and_type(
    format: ProgramImageFormat,
    base_address: Option<u64>,
) -> Result<(String, &'static str), PinaraError> {
    match format {
        ProgramImageFormat::RawBin => {
            let base = base_address.ok_or_else(|| {
                PinaraError::InvalidState(
                    crate::tr!("core.flash.err_raw_bin_missing_base_addr").to_string(),
                )
            })?;
            Ok((format!("0x{base:08x}"), format.openocd_type()))
        }
        ProgramImageFormat::IntelHex | ProgramImageFormat::Elf => {
            let offset = base_address.map_or_else(|| "0".to_string(), |b| format!("0x{b:08x}"));
            Ok((offset, format.openocd_type()))
        }
    }
}

/// Normalizes a filesystem path for OpenOCD / GDB commands, relativizing it against `working_dir`
/// when `path` resides inside `working_dir` (so ASCII content-addressed snapshot filenames like
/// `<sha256>.elf` avoid narrow-codepage path failures on non-ASCII Windows user directories).
pub fn normalize_openocd_path_in_dir(
    path: &Path,
    working_dir: Option<&Path>,
) -> Result<String, PinaraError> {
    if let Some(cwd) = working_dir {
        let clean_path = normalize_lexical_path(&strip_windows_verbatim_prefix(path));
        let clean_cwd = normalize_lexical_path(&strip_windows_verbatim_prefix(cwd));
        if let Ok(rel) = clean_path.strip_prefix(&clean_cwd)
            && !rel.as_os_str().is_empty()
        {
            return normalize_openocd_path(rel);
        }
        // Handle Windows drive-letter or directory case differences via `FilePathKey`.
        if let (Some(parent), Some(name)) = (clean_path.parent(), clean_path.file_name())
            && FilePathKey::from_path(parent) == FilePathKey::from_path(&clean_cwd)
        {
            return normalize_openocd_path(Path::new(name));
        }
    }
    normalize_openocd_path(path)
}
/// Normalizes a filesystem path for OpenOCD Tcl commands on Windows & POSIX:
/// strips Windows `\\?\` verbatim prefix and converts `\` to `/`.
pub fn normalize_openocd_path(path: &Path) -> Result<String, PinaraError> {
    let stripped = strip_windows_verbatim_prefix(path);
    let raw = stripped.to_string_lossy();
    if raw.is_empty() {
        return Err(PinaraError::InvalidState(
            crate::tr!("core.flash.err_openocd_path_empty").to_string(),
        ));
    }
    if raw.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
        return Err(PinaraError::InvalidState(crate::tr!(
            "core.flash.err_openocd_path_control_char",
            raw = raw
        )));
    }
    Ok(raw.replace('\\', "/"))
}

/// Escapes a string so it can be embedded safely inside Tcl double quotes (`"..."`)
/// passed to OpenOCD `-c`.
pub fn escape_openocd_tcl_string(input: &str) -> Result<String, PinaraError> {
    if input.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
        return Err(PinaraError::InvalidState(
            crate::tr!("core.flash.err_openocd_tcl_control_char").to_string(),
        ));
    }
    let mut out = String::with_capacity(input.len() + 8);
    for ch in input.chars() {
        match ch {
            '\\' | '"' | '$' | '[' | ']' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    Ok(out)
}

/// Builds a validated OpenOCD argument vector for flashing a snapshot ELF.
///
/// Always disables `gdb_port`/`tcl_port`/`telnet_port` to prevent TCP port collisions with
/// other OpenOCD instances, and explicitly selects `transport select <swd|jtag>` before
/// sourcing the target script.
pub fn build_openocd_flash_plan(
    profile: &DeviceProfile,
    selector: &ProbeSelector,
    snapshot_elf_path: &Path,
    options: &FlashOptions,
    extra_search_dirs: &[PathBuf],
) -> Result<OpenOcdCommandPlan, PinaraError> {
    let image = ProgramImageRef {
        format: ProgramImageFormat::Elf,
        path: snapshot_elf_path,
        sha256: "",
        byte_len: 0,
        base_address: None,
        is_separate_from_symbols: false,
    };
    build_openocd_flash_plan_with_image(profile, selector, &image, options, None, extra_search_dirs)
}

/// Builds a validated OpenOCD argument vector supporting bound `-s <scripts_dir>` and separate
/// `.elf`/`.axf`, `.hex`, or `.bin` (+ `base_address`) programming images (§5.1 / §5.2).
pub fn build_openocd_flash_plan_with_image(
    profile: &DeviceProfile,
    selector: &ProbeSelector,
    program_image: &ProgramImageRef<'_>,
    options: &FlashOptions,
    bound_scripts_dir: Option<&Path>,
    extra_search_dirs: &[PathBuf],
) -> Result<OpenOcdCommandPlan, PinaraError> {
    if program_image.format == ProgramImageFormat::RawBin && program_image.base_address.is_none() {
        return Err(PinaraError::InvalidState(
            crate::tr!("core.flash.err_raw_bin_requires_base_address").to_string(),
        ));
    }
    let img_norm = normalize_openocd_path(program_image.path)?;
    let img_tcl = escape_openocd_tcl_string(&img_norm)?;
    let (offset, img_type) =
        openocd_image_offset_and_type(program_image.format, program_image.base_address)?;

    let search_dirs = merge_openocd_search_dirs(bound_scripts_dir, extra_search_dirs);
    let mut args = build_common_openocd_prefix_args(profile, selector, &search_dirs)?;

    let mut program_cmd = format!("program \"{img_tcl}\" \"{offset} {img_type}\"");
    if options.verify {
        program_cmd.push_str(" verify");
    }
    if options.reset_and_run {
        program_cmd.push_str(" reset");
    }
    program_cmd.push_str(" exit");

    args.push("-c".to_string());
    args.push(program_cmd);

    Ok(OpenOcdCommandPlan {
        args,
        normalized_elf_path: Some(img_norm),
    })
}

/// Builds a validated OpenOCD argument vector for flashing a `BuildArtifact` (honoring any bound `.bin`/`.hex`/`.elf`
/// write image while preserving full Tcl escaping and `RawBin` base address offset).
pub fn build_openocd_flash_plan_for_artifact(
    profile: &DeviceProfile,
    selector: &ProbeSelector,
    artifact: &BuildArtifact,
    options: &FlashOptions,
    extra_search_dirs: &[PathBuf],
) -> Result<OpenOcdCommandPlan, PinaraError> {
    if let Some(bound) = &artifact.program_image {
        bound.validate_meta().map_err(PinaraError::InvalidState)?;
    }
    build_openocd_flash_plan_with_image(
        profile,
        selector,
        &artifact.program_image_ref(),
        options,
        None,
        extra_search_dirs,
    )
}

/// Builds the paired GDB symbol-table path and OpenOCD programming/verification commands for `DebugMode::Launch`.
pub fn build_openocd_debug_flash_plan(
    artifact: &BuildArtifact,
) -> Result<OpenOcdDebugFlashPlan, PinaraError> {
    build_openocd_debug_flash_plan_in_dir(artifact, None)
}

/// Builds the paired GDB symbol-table path and OpenOCD programming/verification commands relative to
/// `working_dir` when the snapshots reside inside `working_dir`.
///
/// Both unbound `.elf`/`.axf` and bound `.bin`/`.hex`/`.elf` images share `openocd_image_offset_and_type`
/// and are programmed + verified by OpenOCD while GDB loads symbols from `symbol_elf_path`.
pub fn build_openocd_debug_flash_plan_in_dir(
    artifact: &BuildArtifact,
    working_dir: Option<&Path>,
) -> Result<OpenOcdDebugFlashPlan, PinaraError> {
    let symbol_elf_path = normalize_openocd_path_in_dir(artifact.symbol_elf_path(), working_dir)?;
    if let Some(bound) = &artifact.program_image {
        bound.validate_meta().map_err(PinaraError::InvalidState)?;
    }
    let img = artifact.program_image_ref();
    let write_image_path = normalize_openocd_path_in_dir(img.path, working_dir)?;
    let escaped_img = escape_openocd_tcl_string(&write_image_path)?;
    let (offset, img_type) = openocd_image_offset_and_type(img.format, img.base_address)?;

    Ok(OpenOcdDebugFlashPlan {
        symbol_elf_path,
        write_image_path,
        monitor_write_command: Some(format!(
            "flash write_image erase \"{escaped_img}\" {offset} {img_type}"
        )),
        monitor_verify_command: format!("verify_image \"{escaped_img}\" {offset} {img_type}"),
    })
}

/// Explicit target connection check. Halts the MCU and leaves it running after probing.
/// Use USB enumeration for adapter discovery.
pub fn build_openocd_probe_plan(
    profile: &DeviceProfile,
    selector: &ProbeSelector,
    extra_search_dirs: &[PathBuf],
) -> Result<OpenOcdCommandPlan, PinaraError> {
    let mut args = build_common_openocd_prefix_args(profile, selector, extra_search_dirs)?;
    args.push("-c".to_string());
    args.push("init; halt; flash probe 0; resume; shutdown".to_string());
    Ok(OpenOcdCommandPlan {
        args,
        normalized_elf_path: None,
    })
}

/// Each built-in target script selects its debug CPU (including cpu0 on H7).
/// Assign only that target a GDB listener and protect its SRAM before init.
pub fn build_openocd_debug_args(
    profile: &DeviceProfile,
    selector: &ProbeSelector,
    port: u16,
) -> Result<Vec<String>, PinaraError> {
    let chip = profile.to_target_chip_spec();
    build_openocd_debug_args_for_chip(&chip, selector, port, None, &[])
}

/// Builds OpenOCD GDB server arguments parameterized by `TargetChipSpec` (`cpu_tap_name`),
/// `ProbeSelector` (`raw_serial` + interface script), and bound `-s <scripts_dir>` (D2-01 / F2-02).
pub fn build_openocd_debug_args_for_chip(
    chip: &TargetChipSpec,
    selector: &ProbeSelector,
    port: u16,
    bound_scripts_dir: Option<&Path>,
    extra_search_dirs: &[PathBuf],
) -> Result<Vec<String>, PinaraError> {
    chip.validate()?;
    let profile = chip.to_device_profile(selector.probe_kind, DeviceBackendKind::OpenOcd);
    let search_dirs = merge_openocd_search_dirs(bound_scripts_dir, extra_search_dirs);
    let mut args = build_common_openocd_prefix_args(&profile, selector, &search_dirs)?;
    let tap = chip.effective_cpu_tap_expression();
    for command in [
        format!("bindto 127.0.0.1; {tap} configure -gdb-port {port} -work-area-backup 1"),
        format!(
            "set pinara_detach resume; {tap} configure -event gdb-detach {{ $::pinara_detach; shutdown }}"
        ),
    ] {
        args.extend(["-c".into(), command]);
    }
    Ok(args)
}

pub fn merge_openocd_search_dirs(
    bound_scripts_dir: Option<&Path>,
    extra_search_dirs: &[PathBuf],
) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(extra_search_dirs.len() + 1);
    if let Some(dir) = bound_scripts_dir {
        out.push(dir.to_path_buf());
    }
    for dir in extra_search_dirs {
        if !out.iter().any(|existing| existing == dir) {
            out.push(dir.clone());
        }
    }
    out
}

/// Explicit ST-LINK maintenance operations isolated from ordinary flash flows (F2-03).
///
/// Irreversible Option Byte locking (such as RDP Level 2 `0xCC`) and reading/extracting protected
/// Flash data (`-r` / `-u`) are strictly prohibited by type design.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StLinkMaintenanceAction {
    /// Non-destructive hotplug inspection of Device ID, Flash size, and Option Bytes (`-ob displ`).
    ReadDeviceInfo,
    /// Full internal/external Flash chip erase (`-e all`); requires explicit user confirmation.
    MassErase,
    /// Official STM32CubeProgrammer RDP regression to Level 0 (`-rdu`); triggers hardware mass erase and requires explicit user confirmation.
    UnlockReadProtectionLevel0,
}

impl StLinkMaintenanceAction {
    pub const fn is_destructive(self) -> bool {
        matches!(
            self,
            StLinkMaintenanceAction::MassErase
                | StLinkMaintenanceAction::UnlockReadProtectionLevel0
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            StLinkMaintenanceAction::ReadDeviceInfo => crate::tr!("core.flash.maint_read_info"),
            StLinkMaintenanceAction::MassErase => crate::tr!("core.flash.maint_mass_erase"),
            StLinkMaintenanceAction::UnlockReadProtectionLevel0 => {
                crate::tr!("core.flash.maint_unlock_rdp0")
            }
        }
    }
}

/// Parses a hexadecimal or decimal STM32 Device ID / `DBGMCU_IDCODE` and extracts the 12-bit `DEV_ID`.
pub fn parse_stm32_dev_id(raw: &str) -> Option<u16> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let val = if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u32::from_str_radix(hex.trim(), 16).ok()?
    } else {
        u32::from_str_radix(trimmed, 16)
            .ok()
            .or_else(|| trimmed.parse::<u32>().ok())?
    };
    if val == 0 {
        return None;
    }
    Some((val & 0x0FFF) as u16)
}

/// Compares expected vs observed STM32 Device IDs (`0x410` matches `0x00006410`, while `0x410 != 0x414`).
pub fn stm32_device_ids_match(expected: &str, observed: &str) -> bool {
    match (parse_stm32_dev_id(expected), parse_stm32_dev_id(observed)) {
        (Some(exp), Some(obs)) => exp == obs,
        _ => false,
    }
}

/// Erase target scope bound into a destructive `StLinkMaintenanceConfirmation` (P1-3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StLinkEraseScope {
    InternalFlashAll {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        flash_size_kib: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        external_loader: Option<PathBuf>,
    },
    RdpLevel0RegressionFullChip {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        flash_size_kib: Option<u32>,
    },
}

impl StLinkEraseScope {
    pub fn for_action(
        action: StLinkMaintenanceAction,
        chip: &TargetChipSpec,
        observed_flash_size_kib: Option<u32>,
    ) -> Option<Self> {
        let flash_size_kib = observed_flash_size_kib.or_else(|| chip.flash_size_kib());
        match action {
            StLinkMaintenanceAction::ReadDeviceInfo => None,
            StLinkMaintenanceAction::MassErase => Some(Self::InternalFlashAll {
                flash_size_kib,
                external_loader: chip.external_loader.clone(),
            }),
            StLinkMaintenanceAction::UnlockReadProtectionLevel0 => {
                Some(Self::RdpLevel0RegressionFullChip { flash_size_kib })
            }
        }
    }

    pub fn describe(&self) -> String {
        let fmt_flash = |kib: Option<u32>| match kib {
            Some(k) if k > 0 => format!("{k} KiB"),
            _ => crate::tr!("core.flash.maint_flash_unknown").to_owned(),
        };
        match self {
            Self::InternalFlashAll {
                flash_size_kib,
                external_loader,
            } => {
                let loader_suffix = external_loader
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map(|n| {
                        crate::tr!(
                            "core.flash.maint_scope_external_loader_suffix",
                            loader = n.to_string_lossy()
                        )
                    })
                    .unwrap_or_default();
                crate::tr!(
                    "core.flash.maint_scope_mass_erase",
                    flash = fmt_flash(*flash_size_kib),
                    loader = loader_suffix
                )
            }
            Self::RdpLevel0RegressionFullChip { flash_size_kib } => crate::tr!(
                "core.flash.maint_scope_rdp0",
                flash = fmt_flash(*flash_size_kib)
            ),
        }
    }
}

/// Actual connected target MCU and ST-LINK identity observed under an active maintenance lease (P1-3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedStLinkTarget {
    pub probe_serial: String,
    pub device_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_size_kib: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rdp_level: Option<String>,
}

impl ObservedStLinkTarget {
    pub fn from_parsed_cube(
        parsed: &ParsedCubeProgrammerOutput,
        fallback_probe_serial: Option<&str>,
    ) -> Option<Self> {
        let device_id = parsed
            .device_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?
            .to_string();
        let probe_serial = parsed
            .probe_serial
            .as_deref()
            .or(fallback_probe_serial)
            .map(str::trim)
            .filter(|s| !s.is_empty())?
            .to_string();
        Some(Self {
            probe_serial,
            device_id,
            device_name: parsed.device_name.clone(),
            flash_size_kib: parsed.flash_size_kib,
            rdp_level: parsed.rdp_level.clone(),
        })
    }
}
/// Check evidence from a read-only ST-LINK connection before associating a board with a probe.
pub fn validate_observed_stlink_probe(
    selector: &ProbeSelector,
    observed: &ObservedStLinkTarget,
) -> Result<(), PinaraError> {
    if selector.probe_kind != ProbeKind::StLink {
        return Err(PinaraError::InvalidState(crate::tr!(
            "core.flash.err_cube_requires_stlink",
            probe = selector.probe_kind.label()
        )));
    }
    let Some(req_sn) = selector.raw_serial_str() else {
        return Err(PinaraError::InvalidState(
            crate::tr!("core.flash.err_maintenance_requires_unique_stlink_serial").to_string(),
        ));
    };
    if !observed
        .probe_serial
        .trim()
        .eq_ignore_ascii_case(req_sn.trim())
    {
        return Err(PinaraError::InvalidState(crate::tr!(
            "core.flash.err_maintenance_probe_changed",
            expected = req_sn,
            observed = observed.probe_serial
        )));
    }
    if parse_stm32_dev_id(&observed.device_id).is_none() {
        return Err(PinaraError::InvalidState(
            crate::tr!("engine.flash.cube_maint_missing_target_evidence").to_string(),
        ));
    }
    Ok(())
}

/// Validate both the observed probe and the configured part before any maintenance operation.
pub fn validate_observed_stlink_target_for_chip(
    chip: &TargetChipSpec,
    selector: &ProbeSelector,
    observed: &ObservedStLinkTarget,
) -> Result<(), PinaraError> {
    validate_observed_stlink_probe(selector, observed)?;
    if let Some(exp_id) = chip
        .expected_device_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !stm32_device_ids_match(exp_id, &observed.device_id)
    {
        return Err(PinaraError::InvalidState(crate::tr!(
            "core.flash.err_maintenance_target_mismatch",
            observed = observed.device_id,
            expected = exp_id
        )));
    }
    if let Some(obs_name) = observed.device_name.as_deref()
        && let Some(obs_family) = extract_stm32_family_from_text(obs_name)
        && chip.family != Stm32FamilyKind::Custom
        && obs_family != chip.family
    {
        return Err(PinaraError::InvalidState(crate::tr!(
            "core.flash.err_maintenance_target_mismatch",
            observed = format!("{obs_name} ({})", observed.device_id),
            expected = chip.display_name
        )));
    }
    Ok(())
}

fn extract_stm32_family_from_text(text: &str) -> Option<Stm32FamilyKind> {
    let upper = text.to_ascii_uppercase();
    let idx = upper.find("STM32")?;
    Stm32FamilyKind::from_chip_name(&upper[idx..])
}

/// Proof of explicit user confirmation bound to the unique ST-LINK serial, actual observed target MCU,
/// and exact erase scope in the dedicated ST-LINK Maintenance dialog (F2-03 / P1-3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StLinkMaintenanceConfirmation {
    pub action: StLinkMaintenanceAction,
    pub probe_serial: String,
    pub observed_device_id: String,
    pub observed_device_name: Option<String>,
    pub observed_flash_size_kib: Option<u32>,
    pub erase_scope: StLinkEraseScope,
    pub user_confirmed_destructive: bool,
}

impl StLinkMaintenanceConfirmation {
    pub fn from_observed(
        action: StLinkMaintenanceAction,
        chip: &TargetChipSpec,
        observed: &ObservedStLinkTarget,
    ) -> Option<Self> {
        let erase_scope = StLinkEraseScope::for_action(action, chip, observed.flash_size_kib)?;
        Some(Self {
            action,
            probe_serial: observed.probe_serial.clone(),
            observed_device_id: observed.device_id.clone(),
            observed_device_name: observed.device_name.clone(),
            observed_flash_size_kib: observed.flash_size_kib,
            erase_scope,
            user_confirmed_destructive: true,
        })
    }
}

/// Builds `STM32_Programmer_CLI.exe` arguments for ST-LINK Flash programming (including optional `.stldr` External Loader).
pub fn build_cube_programmer_flash_plan(
    chip: &TargetChipSpec,
    selector: &ProbeSelector,
    program_image: &ProgramImageRef<'_>,
    options: &FlashOptions,
) -> Result<Vec<String>, PinaraError> {
    chip.validate()?;
    selector.validate()?;
    if selector.probe_kind != ProbeKind::StLink {
        return Err(PinaraError::InvalidState(crate::tr!(
            "core.flash.err_cube_requires_stlink",
            probe = selector.probe_kind.label()
        )));
    }
    if program_image.format == ProgramImageFormat::RawBin && program_image.base_address.is_none() {
        return Err(PinaraError::InvalidState(
            crate::tr!("core.flash.err_raw_bin_requires_base_address").to_string(),
        ));
    }
    let img_path = validate_cli_path_arg(program_image.path)?;
    let mut args = build_cube_programmer_connect_args(chip.adapter_speed_khz, selector, false)?;
    if let Some(loader) = &chip.external_loader {
        let loader_str = validate_cli_path_arg(loader)?;
        args.push("-el".into());
        args.push(loader_str);
    }
    args.push("-w".into());
    args.push(img_path);
    if program_image.format == ProgramImageFormat::RawBin
        && let Some(addr) = program_image.base_address
    {
        args.push(format!("0x{addr:08X}"));
    }
    if options.verify {
        args.push("-v".into());
    }
    if options.reset_and_run {
        args.push("-rst".into());
    }
    Ok(args)
}

/// Builds `STM32_Programmer_CLI.exe` arguments for an explicit ST-LINK maintenance action.
/// Requires a unique non-empty ST-LINK serial (`sn=`) and refuses any destructive action lacking a
/// target-bound `StLinkMaintenanceConfirmation` matching the probe serial, target chip, and erase scope.
pub fn build_cube_programmer_maintenance_plan(
    chip: &TargetChipSpec,
    selector: &ProbeSelector,
    action: StLinkMaintenanceAction,
    confirmation: Option<&StLinkMaintenanceConfirmation>,
) -> Result<Vec<String>, PinaraError> {
    chip.validate()?;
    selector.validate()?;
    if selector.probe_kind != ProbeKind::StLink {
        return Err(PinaraError::InvalidState(crate::tr!(
            "core.flash.err_cube_requires_stlink",
            probe = selector.probe_kind.label()
        )));
    }
    let Some(req_sn) = selector.raw_serial_str() else {
        return Err(PinaraError::InvalidState(
            crate::tr!("core.flash.err_maintenance_requires_unique_stlink_serial").to_string(),
        ));
    };
    if action.is_destructive() {
        let Some(c) = confirmation else {
            return Err(PinaraError::InvalidState(crate::tr!(
                "core.flash.err_maintenance_confirmation_required",
                action = action.label()
            )));
        };
        if !c.user_confirmed_destructive || c.action != action {
            return Err(PinaraError::InvalidState(crate::tr!(
                "core.flash.err_maintenance_confirmation_required",
                action = action.label()
            )));
        }
        if c.probe_serial.trim().is_empty()
            || !c.probe_serial.trim().eq_ignore_ascii_case(req_sn.trim())
        {
            return Err(PinaraError::InvalidState(crate::tr!(
                "core.flash.err_maintenance_probe_changed",
                expected = c.probe_serial,
                observed = req_sn
            )));
        }
        let observed = ObservedStLinkTarget {
            probe_serial: c.probe_serial.clone(),
            device_id: c.observed_device_id.clone(),
            device_name: c.observed_device_name.clone(),
            flash_size_kib: c.observed_flash_size_kib,
            rdp_level: None,
        };
        validate_observed_stlink_target_for_chip(chip, selector, &observed)?;
        let expected_scope = StLinkEraseScope::for_action(action, chip, c.observed_flash_size_kib);
        if expected_scope.as_ref() != Some(&c.erase_scope) {
            return Err(PinaraError::InvalidState(
                crate::tr!("core.flash.err_maintenance_scope_mismatch").to_string(),
            ));
        }
    }

    let hotplug = action == StLinkMaintenanceAction::ReadDeviceInfo;
    let mut args = build_cube_programmer_connect_args(chip.adapter_speed_khz, selector, hotplug)?;
    match action {
        StLinkMaintenanceAction::ReadDeviceInfo => {
            args.push("-ob".into());
            args.push("displ".into());
        }
        StLinkMaintenanceAction::MassErase => {
            if let Some(loader) = &chip.external_loader {
                let loader_str = validate_cli_path_arg(loader)?;
                args.push("-el".into());
                args.push(loader_str);
            }
            args.push("-e".into());
            args.push("all".into());
        }
        StLinkMaintenanceAction::UnlockReadProtectionLevel0 => {
            args.push("-rdu".into());
        }
    }
    Ok(args)
}

/// Read the target identity through a specific ST-LINK, without a configured MCU or a write.
pub fn build_cube_probe_plan(
    selector: &ProbeSelector,
    speed_khz: Option<u32>,
) -> Result<Vec<String>, PinaraError> {
    selector.validate()?;
    if selector.probe_kind != ProbeKind::StLink || selector.raw_serial_str().is_none() {
        return Err(PinaraError::InvalidState(
            crate::tr!("core.flash.err_maintenance_requires_unique_stlink_serial").into(),
        ));
    }
    build_cube_programmer_connect_args(speed_khz, selector, true)
}

fn build_cube_programmer_connect_args(
    speed_khz: Option<u32>,
    selector: &ProbeSelector,
    hotplug: bool,
) -> Result<Vec<String>, PinaraError> {
    let mut args = vec!["-c".to_string(), "port=SWD".to_string()];
    if let Some(sn) = selector.raw_serial_str() {
        args.push(format!("sn={sn}"));
    }
    if hotplug {
        args.push("mode=HOTPLUG".to_string());
    }
    if let Some(speed) = speed_khz {
        args.push(format!("freq={speed}"));
    }
    Ok(args)
}

/// Builds `pyocd flash` arguments consuming optional CMSIS-Pack `.pack` / directory `.FLM` algorithms (F2-03).
pub fn build_pyocd_flash_plan(
    chip: &TargetChipSpec,
    selector: &ProbeSelector,
    program_image: &ProgramImageRef<'_>,
    options: &FlashOptions,
) -> Result<Vec<String>, PinaraError> {
    chip.validate()?;
    selector.validate()?;
    let target = chip
        .pyocd_target
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            PinaraError::InvalidState(crate::tr!(
                "core.flash.err_pyocd_missing_target",
                chip = chip.display_name
            ))
        })?;
    if program_image.format == ProgramImageFormat::RawBin && program_image.base_address.is_none() {
        return Err(PinaraError::InvalidState(
            crate::tr!("core.flash.err_raw_bin_requires_base_address").to_string(),
        ));
    }
    let img_path = validate_cli_path_arg(program_image.path)?;

    let mut args = vec![
        "flash".to_string(),
        "--no-config".to_string(),
        "-t".to_string(),
        target.to_string(),
    ];
    if let Some(sn) = selector.raw_serial_str() {
        args.push("-u".to_string());
        args.push(sn.to_string());
    }
    if let Some(pack) = &chip.pack_path {
        args.push("--pack".to_string());
        args.push(validate_cli_path_arg(pack)?);
    }
    if let Some(speed) = chip.adapter_speed_khz {
        args.push("-f".to_string());
        args.push(format!("{speed}k"));
    }
    match program_image.format {
        ProgramImageFormat::Elf => {
            args.push("--format".to_string());
            args.push("elf".to_string());
        }
        ProgramImageFormat::IntelHex => {
            args.push("--format".to_string());
            args.push("hex".to_string());
        }
        ProgramImageFormat::RawBin => {
            args.push("--format".to_string());
            args.push("bin".to_string());
            if let Some(addr) = program_image.base_address {
                args.push("--base-address".to_string());
                args.push(format!("0x{addr:08X}"));
            }
        }
    }
    if !options.reset_and_run {
        args.push("--no-reset".to_string());
    }
    args.push(img_path);
    Ok(args)
}

/// Builds `pyocd json --probes --no-config` arguments to enumerate connected probe UIDs for exact
/// equality verification before running `pyocd -u` (which otherwise performs substring matching).
pub fn build_pyocd_probe_list_args() -> Vec<String> {
    vec![
        "json".to_string(),
        "--probes".to_string(),
        "--no-config".to_string(),
    ]
}

/// Parses `unique_id` values from `pyocd json --probes` JSON output.
pub fn parse_pyocd_probe_uids(output: &str) -> Result<Vec<String>, String> {
    let val: serde_json::Value = serde_json::from_str(output.trim())
        .map_err(|err| crate::tr!("core.flash.pyocd_invalid_probe_output", err = err))?;
    let list = val
        .get("boards")
        .or_else(|| val.get("probes"))
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| crate::tr!("core.flash.pyocd_missing_probe_array").to_string())?;
    let mut uids = Vec::with_capacity(list.len());
    for item in list {
        if let Some(uid) = item
            .get("unique_id")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            uids.push(uid.to_string());
        }
    }
    Ok(uids)
}

/// Enforces exact case-sensitive probe UID matching and rejects pyOCD `-u` substring collisions.
pub fn verify_pyocd_exact_probe_uid(
    available_uids: &[String],
    selector: &ProbeSelector,
) -> Result<String, String> {
    if let Some(expected) = selector.raw_serial_str() {
        let exact_count = available_uids
            .iter()
            .filter(|u| u.as_str() == expected)
            .count();
        if exact_count == 0 {
            let avail_desc = if available_uids.is_empty() {
                "none".to_string()
            } else {
                available_uids.join(", ")
            };
            return Err(crate::tr!(
                "core.flash.err_pyocd_probe_not_exact",
                expected = expected,
                available = avail_desc
            ));
        }
        let needle = expected.to_ascii_lowercase();
        let substr_matches: Vec<&str> = available_uids
            .iter()
            .map(String::as_str)
            .filter(|u| u.to_ascii_lowercase().contains(&needle))
            .collect();
        if exact_count > 1 || substr_matches.len() > 1 {
            return Err(crate::tr!(
                "core.flash.err_pyocd_probe_ambiguous",
                expected = expected,
                available = substr_matches.join(", ")
            ));
        }
        Ok(expected.to_string())
    } else {
        match available_uids {
            [] => Err(crate::tr!("core.flash.err_pyocd_probe_none").to_string()),
            [single] => Ok(single.clone()),
            many => Err(crate::tr!(
                "core.flash.err_pyocd_probe_choice_required",
                available = many.join(", ")
            )),
        }
    }
}

/// Builds `pyocd cmd` batch arguments reading back programmed memory ranges via `savemem` for byte-exact verification.
pub fn build_pyocd_readback_plan(
    chip: &TargetChipSpec,
    exact_uid: &str,
    readbacks: &[(u64, usize, PathBuf)],
) -> Result<Vec<String>, PinaraError> {
    chip.validate()?;
    let target = chip
        .pyocd_target
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            PinaraError::InvalidState(crate::tr!(
                "core.flash.err_pyocd_missing_target",
                chip = chip.display_name
            ))
        })?;
    let mut args = vec![
        "cmd".to_string(),
        "--no-config".to_string(),
        "-t".to_string(),
        target.to_string(),
    ];
    let trimmed_uid = exact_uid.trim();
    if !trimmed_uid.is_empty() {
        args.push("-u".to_string());
        args.push(trimmed_uid.to_string());
    }
    if let Some(pack) = &chip.pack_path {
        args.push("--pack".to_string());
        args.push(validate_cli_path_arg(pack)?);
    }
    if let Some(speed) = chip.adapter_speed_khz {
        args.push("-f".to_string());
        args.push(format!("{speed}k"));
    }
    args.push("-M".to_string());
    args.push("halt".to_string());
    for (addr, len, out_path) in readbacks {
        let out_str = normalize_openocd_path(out_path)?;
        args.push("-c".to_string());
        args.push(format!("savemem 0x{addr:08X} {len} \"{out_str}\""));
    }
    Ok(args)
}

/// Builds `pyocd reset` arguments to explicitly reset and run the target after verified programming.
pub fn build_pyocd_reset_plan(
    chip: &TargetChipSpec,
    exact_uid: &str,
) -> Result<Vec<String>, PinaraError> {
    chip.validate()?;
    let target = chip
        .pyocd_target
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            PinaraError::InvalidState(crate::tr!(
                "core.flash.err_pyocd_missing_target",
                chip = chip.display_name
            ))
        })?;
    let mut args = vec![
        "reset".to_string(),
        "--no-config".to_string(),
        "-t".to_string(),
        target.to_string(),
    ];
    let trimmed_uid = exact_uid.trim();
    if !trimmed_uid.is_empty() {
        args.push("-u".to_string());
        args.push(trimmed_uid.to_string());
    }
    if let Some(pack) = &chip.pack_path {
        args.push("--pack".to_string());
        args.push(validate_cli_path_arg(pack)?);
    }
    if let Some(speed) = chip.adapter_speed_khz {
        args.push("-f".to_string());
        args.push(format!("{speed}k"));
    }
    Ok(args)
}

/// Builds `pyocd gdbserver` arguments for CMSIS-DAP + CMSIS-Pack `.FLM` source debugging (F2-03).
pub fn build_pyocd_gdbserver_args(
    chip: &TargetChipSpec,
    selector: &ProbeSelector,
    port: u16,
) -> Result<Vec<String>, PinaraError> {
    chip.validate()?;
    selector.validate()?;
    let target = chip
        .pyocd_target
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            PinaraError::InvalidState(crate::tr!(
                "core.flash.err_pyocd_missing_target",
                chip = chip.display_name
            ))
        })?;
    let mut args = vec![
        "gdbserver".to_string(),
        "--no-config".to_string(),
        "-O".to_string(),
        "resume_on_disconnect=false".to_string(),
        "--port".to_string(),
        port.to_string(),
        "-t".to_string(),
        target.to_string(),
    ];
    if let Some(sn) = selector.raw_serial_str() {
        args.push("-u".to_string());
        args.push(sn.to_string());
    }
    if let Some(pack) = &chip.pack_path {
        args.push("--pack".to_string());
        args.push(validate_cli_path_arg(pack)?);
    }
    if let Some(speed) = chip.adapter_speed_khz {
        args.push("-f".to_string());
        args.push(format!("{speed}k"));
    }
    Ok(args)
}

fn validate_cli_path_arg(path: &Path) -> Result<String, PinaraError> {
    let stripped = strip_windows_verbatim_prefix(path);
    let raw = stripped.to_string_lossy();
    if raw.is_empty() {
        return Err(PinaraError::InvalidState(
            crate::tr!("core.flash.err_openocd_path_empty").to_string(),
        ));
    }
    if raw.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
        return Err(PinaraError::InvalidState(crate::tr!(
            "core.flash.err_openocd_path_control_char",
            raw = raw
        )));
    }
    Ok(raw.into_owned())
}

pub fn build_common_openocd_prefix_args(
    profile: &DeviceProfile,
    selector: &ProbeSelector,
    extra_search_dirs: &[PathBuf],
) -> Result<Vec<String>, PinaraError> {
    profile.validate()?;
    selector.validate()?;
    if selector.probe_kind != profile.probe_kind {
        return Err(PinaraError::InvalidState(
            crate::tr!("core.flash.err_probe_kind_mismatch").into(),
        ));
    }
    let mut args = Vec::with_capacity(14 + extra_search_dirs.len() * 2);

    for dir in extra_search_dirs {
        let dir_norm = normalize_openocd_path(dir)?;
        args.push("-s".to_string());
        args.push(dir_norm);
    }

    // Prevent port 3333/4444/6666 conflicts when multiple probes or sessions coexist.
    args.push("-c".to_string());
    args.push("gdb_port disabled; tcl_port disabled; telnet_port disabled".to_string());

    args.push("-f".to_string());
    args.push(profile.interface_script.trim().to_string());

    if let Some(serial) = selector.normalized_serial() {
        let escaped = escape_openocd_tcl_string(&serial)?;
        args.push("-c".to_string());
        args.push(format!("adapter serial \"{escaped}\""));
    }

    args.push("-c".to_string());
    args.push(format!(
        "transport select {}",
        profile.transport.openocd_name()
    ));

    args.push("-f".to_string());
    args.push(profile.target_script.trim().to_string());

    if let Some(speed_khz) = profile.adapter_speed_khz {
        args.push("-c".to_string());
        args.push(format!("adapter speed {speed_khz}"));
    }

    Ok(args)
}

/// Factual telemetry and milestone markers parsed from raw OpenOCD stdout/stderr output.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedOpenOcdOutput {
    pub probe_firmware: Option<String>,
    pub probe_vid_pid: Option<String>,
    pub target_voltage_v: Option<f32>,
    pub swd_dpidr: Option<String>,
    pub device_id: Option<String>,
    pub flash_size_kib: Option<u32>,
    pub programming_started: bool,
    pub programming_finished: bool,
    pub programming_failed: bool,
    pub verify_started: bool,
    pub verified_ok: bool,
    pub verify_failed: bool,
    pub reset_triggered: bool,
    pub reset_failed: bool,
}

/// Parses factual markers and hardware telemetry from raw OpenOCD output.
pub fn parse_openocd_output(output: &str) -> ParsedOpenOcdOutput {
    let mut parsed = ParsedOpenOcdOutput::default();

    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }

        // e.g. "Info : STLINK V2J46S7 (API v2) VID:PID 0483:3748"
        if let Some(rest) = after_substring(line, "STLINK ") {
            if let Some(fw) = rest.split_whitespace().next()
                && !fw.is_empty()
            {
                parsed.probe_firmware = Some(format!("STLINK {fw}"));
            }
            if let Some(vp_rest) = after_substring(rest, "VID:PID ")
                && let Some(vp) = vp_rest.split_whitespace().next()
            {
                parsed.probe_vid_pid = Some(vp.to_string());
            }
        }

        // e.g. "Info : Target voltage: 3.198941"
        if let Some(rest) = after_substring(line, "Target voltage:")
            && let Some(tok) = rest.split_whitespace().next()
            && let Ok(v) = tok.parse::<f32>()
        {
            parsed.target_voltage_v = Some(v);
        }

        // e.g. "Info : SWD DPIDR 0x1ba01477"
        if let Some(rest) = after_substring(line, "SWD DPIDR ")
            && let Some(tok) = rest.split_whitespace().next()
        {
            parsed.swd_dpidr = Some(tok.to_string());
        }

        // e.g. "Info : device id = 0x00006410"
        if let Some(rest) = after_substring(line, "device id =")
            && let Some(tok) = rest.split_whitespace().next()
        {
            parsed.device_id = Some(tok.to_string());
        }

        // e.g. "Info : flash size = 64 KiB" or "Info : flash size = 64kbytes"
        if let Some(rest) = after_substring(line, "flash size =")
            && let Some(kib) = parse_kib_prefix(rest.trim())
        {
            parsed.flash_size_kib = Some(kib);
        }

        if line.contains("** Programming Started **") {
            parsed.programming_started = true;
        }
        if line.contains("** Programming Finished **") {
            parsed.programming_finished = true;
        }
        if line.contains("** Programming Failed **") {
            parsed.programming_failed = true;
        }
        if line.contains("** Verify Started **") {
            parsed.verify_started = true;
        }
        if line.contains("** Verified OK **") {
            parsed.verified_ok = true;
        }
        if line.contains("** Verify Failed **") {
            parsed.verify_failed = true;
        }
        if line.contains("** Resetting Target **") {
            parsed.reset_triggered = true;
        }
        if line.contains("** Reset Failed **") {
            parsed.reset_failed = true;
        }
    }

    parsed
}

fn after_substring<'a>(haystack: &'a str, needle: &str) -> Option<&'a str> {
    haystack
        .find(needle)
        .map(|idx| &haystack[idx + needle.len()..])
}

fn parse_kib_prefix(s: &str) -> Option<u32> {
    let digits_len = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_len == 0 {
        return None;
    }
    let val: u32 = s[..digits_len].parse().ok()?;
    let unit = s[digits_len..].trim_start().to_ascii_lowercase();
    if unit.starts_with("kib") || unit.starts_with("kb") || unit.starts_with("kbytes") {
        Some(val)
    } else if unit.starts_with("mib") || unit.starts_with("mb") {
        val.checked_mul(1024)
    } else {
        None
    }
}

/// Classifies an OpenOCD flash failure into the structured taxonomy from Development Plan §9.3.
///
/// Only uses explicit backend markers and error strings; falls back to `Unknown` when
/// evidence is ambiguous rather than guessing a destructive fix.
pub fn classify_flash_failure(output: &str, parsed: &ParsedOpenOcdOutput) -> FlashFailureKind {
    if parsed.verify_failed {
        return FlashFailureKind::VerifyFailed;
    }
    if parsed.reset_failed {
        return FlashFailureKind::ResetFailed;
    }

    let lower = output.to_ascii_lowercase();

    // Check explicit verify/reset errors even if OpenOCD banner was omitted.
    if lower.contains("checksum mismatch")
        || lower.contains("verify failed")
        || lower.contains("diff 0 address")
    {
        return FlashFailureKind::VerifyFailed;
    }

    if lower.contains("unable to reset target") || lower.contains("reset failed") {
        return FlashFailureKind::ResetFailed;
    }

    // Probe busy / claimed by another process
    if lower.contains("libusb_error_busy")
        || lower.contains("already in use")
        || lower.contains("resource busy")
        || lower.contains("cannot claim interface")
    {
        return FlashFailureKind::ProbeBusy;
    }

    // USB / Windows WinUSB driver permission or binding issues
    if lower.contains("libusb_error_access")
        || lower.contains("libusb_error_not_supported")
        || lower.contains("libusb_error_io")
        || lower.contains("winusb")
        || lower.contains("libusb_open() failed with libusb_error_access")
    {
        return FlashFailureKind::UsbDriverError;
    }

    // Probe not connected / serial mismatch
    if lower.contains("libusb_error_not_found")
        || lower.contains("no st-link")
        || lower.contains("unable to find a matching cmsis-dap")
        || lower.contains("cannot find j-link")
        || lower.contains("no device found")
        || (lower.contains("open failed")
            && !parsed.programming_started
            && parsed.probe_firmware.is_none())
    {
        return FlashFailureKind::ProbeNotFound;
    }

    // Low/absent target voltage or wrong target IDCODE
    if parsed.target_voltage_v.is_some_and(|v| v < 1.5)
        || lower.contains("target voltage may be too low")
        || lower.contains("target voltage: 0.")
        || lower.contains("unexpected idcode")
        || lower.contains("wrong device")
    {
        return FlashFailureKind::TargetPowerOrConfigMismatch;
    }

    // Flash bank / algorithm / protection mismatch
    if lower.contains("cannot identify target as a stm32")
        || lower.contains("flash size failed")
        || lower.contains("auto_probe failed")
        || lower.contains("readout protection")
        || lower.contains("device is read-protected")
        || lower.contains("flash memory is protected")
        || lower.contains("no flash bank found")
    {
        return FlashFailureKind::FlashAlgorithmOrTargetMismatch;
    }

    // Explicit programming write failure
    if parsed.programming_failed
        || lower.contains("error writing to flash")
        || lower.contains("failed writing")
        || lower.contains("flash write failed")
    {
        return FlashFailureKind::ProgramWriteFailed;
    }

    // SWD / debug-port connection failure
    if lower.contains("init mode failed (unable to connect to the target)")
        || lower.contains("error connecting dp")
        || lower.contains("examination failed")
        || lower.contains("timed out while waiting for target halted")
        || lower.contains("swd ack not ok")
        || lower.contains("jtag-dp sticky error")
        || lower.contains("communication failure")
    {
        return FlashFailureKind::SwdConnectionFailed;
    }

    FlashFailureKind::Unknown
}

/// Telemetry and milestone markers parsed from `STM32_Programmer_CLI` stdout/stderr.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedCubeProgrammerOutput {
    pub probe_serial: Option<String>,
    pub probe_firmware: Option<String>,
    pub target_voltage_v: Option<f32>,
    pub device_id: Option<String>,
    pub device_name: Option<String>,
    pub flash_size_kib: Option<u32>,
    pub rdp_level: Option<String>,
    pub download_complete: bool,
    pub verified_ok: bool,
    pub mass_erase_complete: bool,
    pub rdp_unprotected_ok: bool,
    pub reset_triggered: bool,
}

pub fn parse_cube_programmer_output(output: &str) -> ParsedCubeProgrammerOutput {
    let mut parsed = ParsedCubeProgrammerOutput::default();
    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if let Some(rest) =
            after_substring(line, "ST-LINK SN  :").or_else(|| after_substring(line, "ST-LINK SN :"))
        {
            let sn = rest.trim();
            if !sn.is_empty() {
                parsed.probe_serial = Some(sn.to_string());
            }
        }
        if let Some(rest) =
            after_substring(line, "ST-LINK FW  :").or_else(|| after_substring(line, "ST-LINK FW :"))
        {
            let fw = rest.trim();
            if !fw.is_empty() {
                parsed.probe_firmware = Some(fw.to_string());
            }
        }
        if let Some(rest) =
            after_substring(line, "Voltage     :").or_else(|| after_substring(line, "Voltage :"))
        {
            let tok = rest.trim().trim_end_matches('V').trim();
            if let Ok(v) = tok.parse::<f32>() {
                parsed.target_voltage_v = Some(v);
            }
        }
        if let Some(rest) =
            after_substring(line, "Device ID   :").or_else(|| after_substring(line, "Device ID :"))
            && let Some(tok) = rest.split_whitespace().next()
        {
            parsed.device_id = Some(tok.to_string());
        }
        if let Some(rest) = after_substring(line, "Device name :")
            .or_else(|| after_substring(line, "Device name   :"))
        {
            let name = rest.trim();
            if !name.is_empty() {
                parsed.device_name = Some(name.to_string());
            }
        }
        if let Some(rest) =
            after_substring(line, "Flash size  :").or_else(|| after_substring(line, "Flash size :"))
            && let Some(kib) = parse_kib_prefix(rest.trim())
        {
            parsed.flash_size_kib = Some(kib);
        }
        if lower.starts_with("rdp") && line.contains(':') {
            parsed.rdp_level = Some(line.to_string());
        }
        if lower.contains("file download complete") {
            parsed.download_complete = true;
        }
        if lower.contains("download verified successfully") {
            parsed.verified_ok = true;
        }
        if lower.contains("mass erase successfully achieved") {
            parsed.mass_erase_complete = true;
        }
        if (lower.contains("read unprotect") && lower.contains("successfully"))
            || lower.contains("read out protection deactivated")
            || lower.contains("option bytes successfully programmed")
        {
            parsed.rdp_unprotected_ok = true;
        }
        if lower.contains("software reset is performed")
            || lower.contains("hardware reset is performed")
            || lower.contains("system reset is performed")
            || lower.contains("core reset is performed")
            || lower.contains("application is running")
        {
            parsed.reset_triggered = true;
        }
    }
    parsed
}

pub fn classify_cube_programmer_failure(output: &str) -> FlashFailureKind {
    let lower = output.to_ascii_lowercase();
    if lower.contains("no st-link detected") || lower.contains("st-link error (dev_connect_err)") {
        FlashFailureKind::ProbeNotFound
    } else if lower.contains("dev_usb_comm_err") || lower.contains("busy") {
        FlashFailureKind::ProbeBusy
    } else if lower.contains("no stm32 target found") || lower.contains("dev_target_not_halted") {
        FlashFailureKind::SwdConnectionFailed
    } else if lower.contains("read out protection") || lower.contains("rdp") {
        FlashFailureKind::FlashAlgorithmOrTargetMismatch
    } else if lower.contains("verification") && lower.contains("failed") {
        FlashFailureKind::VerifyFailed
    } else if lower.contains("failed to download") || lower.contains("error: failed to erase") {
        FlashFailureKind::ProgramWriteFailed
    } else {
        FlashFailureKind::Unknown
    }
}

/// Telemetry parsed from `pyocd flash` stdout/stderr.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedPyOcdOutput {
    pub programming_finished: bool,
    pub programming_failed: bool,
}

pub fn parse_pyocd_output(output: &str) -> ParsedPyOcdOutput {
    let mut parsed = ParsedPyOcdOutput::default();
    for line in output.lines() {
        let lower = line.trim().to_ascii_lowercase();
        if (lower.contains("flashed ") || lower.contains("programmed "))
            && (lower.contains("page") || lower.contains("byte") || lower.contains("sector"))
        {
            parsed.programming_finished = true;
        }
        if lower.contains("error") || lower.contains("critical") {
            parsed.programming_failed = true;
        }
    }
    parsed
}

pub fn classify_pyocd_failure(output: &str) -> FlashFailureKind {
    let lower = output.to_ascii_lowercase();
    if lower.contains("no connected debug probes") || lower.contains("no probe found") {
        FlashFailureKind::ProbeNotFound
    } else if lower.contains("access denied") || lower.contains("resource busy") {
        FlashFailureKind::ProbeBusy
    } else if lower.contains("target type") && lower.contains("not recognized") {
        FlashFailureKind::FlashAlgorithmOrTargetMismatch
    } else if lower.contains("transfer error") || lower.contains("swd") {
        FlashFailureKind::SwdConnectionFailed
    } else {
        FlashFailureKind::Unknown
    }
}

/// Persistent audit record of one flash operation (Development Plan §9.1).
///
/// Records what Pinara flashed, which probe/profile/ELF snapshot was used, and the
/// backend-confirmed program/verify/reset results. It never claims "device is still running
/// this firmware" without runtime evidence from the MCU.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlashRecord {
    pub schema_version: u32,
    pub record_id: String,
    pub task_id: u64,
    pub workspace_root: PathBuf,
    pub artifact_id: String,
    pub snapshot_elf_path: PathBuf,
    pub elf_sha256: String,
    pub elf_byte_len: u64,
    pub profile_id: String,
    pub profile_display_name: String,
    pub support_tier: SupportTier,
    pub probe_identity: ProbeIdentity,
    pub openocd_path: PathBuf,
    pub openocd_args: Vec<String>,
    #[serde(default)]
    pub backend_kind: DeviceBackendKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chip_id: Option<String>,
    #[serde(
        default,
        alias = "flashed_image_path",
        skip_serializing_if = "Option::is_none"
    )]
    pub program_image_path: Option<PathBuf>,
    #[serde(
        default,
        alias = "flashed_image_sha256",
        skip_serializing_if = "Option::is_none"
    )]
    pub program_image_sha256: Option<String>,
    #[serde(
        default,
        alias = "flashed_image_byte_len",
        skip_serializing_if = "Option::is_none"
    )]
    pub program_image_byte_len: Option<u64>,
    #[serde(
        default,
        alias = "flashed_image_format",
        skip_serializing_if = "Option::is_none"
    )]
    pub program_image_format: Option<ProgramImageFormat>,
    #[serde(
        default,
        alias = "flashed_image_base_address",
        skip_serializing_if = "Option::is_none"
    )]
    pub program_image_base_address: Option<u64>,
    pub started_at_ms: u64,
    pub finished_at_ms: u64,
    pub duration_ms: u64,
    pub status: FlashStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<FlashFailureKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_message: Option<String>,
    pub program_outcome: FlashStepOutcome,
    pub verify_outcome: FlashStepOutcome,
    pub reset_outcome: FlashStepOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_voltage_v: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_flash_size_kib: Option<u32>,
    #[serde(default)]
    pub backend_log_tail: Vec<String>,
    #[serde(default)]
    pub backend_log_truncated: bool,
}

impl FlashRecord {
    /// True ONLY when backend confirmed both programming and verification succeeded.
    pub fn is_verified_success(&self) -> bool {
        self.status == FlashStatus::Succeeded
            && self.program_outcome == FlashStepOutcome::Succeeded
            && self.verify_outcome == FlashStepOutcome::Succeeded
    }
}

/// Validates schema version and mandatory fields on a deserialized `FlashRecord`.
pub fn validate_flash_record(record: &FlashRecord) -> Result<(), PinaraError> {
    if record.schema_version != FLASH_RECORD_SCHEMA_VERSION {
        return Err(PinaraError::UnsupportedSchemaVersion {
            kind: crate::tr!("core.flash.schema_flash_record").to_string(),
            found: record.schema_version,
            supported: FLASH_RECORD_SCHEMA_VERSION,
        });
    }
    if record.record_id.trim().is_empty() {
        return Err(PinaraError::InvalidState(
            crate::tr!("core.flash.err_flash_record_missing_id").to_string(),
        ));
    }
    if record.artifact_id.trim().is_empty() || record.elf_sha256.trim().is_empty() {
        return Err(PinaraError::InvalidState(
            crate::tr!("core.flash.err_flash_record_missing_artifact").to_string(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detected_target_uses_only_consistent_observed_identity_and_capacity() {
        let chip = target_from_stm32_reading("0x00006410", None, 64).unwrap();
        assert_eq!(chip.target_script, "target/stm32f1x.cfg");
        assert_eq!(chip.expected_device_id.as_deref(), Some("0x410"));
        assert_eq!(chip.flash_size_kib(), Some(64));
        assert!(chip.ram_size_kib().is_none() && chip.pyocd_target.is_none());
        assert!(target_from_stm32_reading("0x410", Some("STM32F4"), 64).is_none());
        assert!(target_from_stm32_reading("0x410", None, 512).is_none());
        assert!(target_from_stm32_reading("0x123", None, 64).is_none());
        assert!(target_from_stm32_reading("0x410", None, 0).is_none());
    }

    #[test]
    fn toolchain_targets_match_installed_scripts_and_preserve_known_limits() {
        let targets = [
            "stm32u5x",
            "stm32wbx",
            "stm32wbax",
            "rp2040",
            "nordic/nrf52",
            "1986ве1т",
        ]
        .map(|stem| format!("target/{stem}.cfg"));
        let resolve =
            |part, script| resolve_toolchain_target(part, None, None, script, &targets).unwrap();
        assert_eq!(
            resolve("STM32U575ZITx", None).target_script,
            "target/stm32u5x.cfg"
        );
        assert_eq!(
            resolve("STM32WBA52CG", None).target_script,
            "target/stm32wbax.cfg"
        );
        assert_eq!(resolve("RP2040", None).target_script, "target/rp2040.cfg");
        assert_eq!(
            resolve("nrf52", None).target_script,
            "target/nordic/nrf52.cfg"
        );
        let unicode = resolve("1986ве1т", None);
        assert_eq!(unicode.target_script, "target/1986ве1т.cfg");
        assert!(unicode.pyocd_target.is_none());
        let chip = resolve("Pico", Some("target/rp2040.cfg"));
        let probe = ProbeSelector::any(ProbeKind::CmsisDap);
        let route = DeviceBackendRouter::route(
            &chip,
            &probe,
            DeviceOperationKind::Flash,
            DeviceBackendPreference::Auto,
        )
        .unwrap();
        assert_eq!(route.backend, DeviceBackendKind::OpenOcd);
        assert_eq!(route.device_profile.target_script, "target/rp2040.cfg");
        assert_eq!(chip.effective_cpu_tap_expression(), "[target current]");
        let py = resolve("nRF52840", None);
        assert_eq!(py.pyocd_target.as_deref(), Some("nrf52840"));
        assert_eq!(
            DeviceBackendRouter::route(
                &py,
                &probe,
                DeviceOperationKind::Flash,
                DeviceBackendPreference::Auto
            )
            .unwrap()
            .backend,
            DeviceBackendKind::PyOcdPack
        );
        let packed = resolve_toolchain_target(
            "STM32U575ZITx",
            Some("dfp.pack".into()),
            None,
            None,
            &targets,
        )
        .unwrap();
        assert!(!packed.openocd_native_flash_supported);
        let custom = resolve("STM32F103C8Tx", Some("target/custom.cfg"));
        let profile = custom.to_device_profile(ProbeKind::StLink, DeviceBackendKind::OpenOcd);
        let restored = profile.to_target_chip_spec();
        assert_eq!(restored.target_script, custom.target_script);
        assert_eq!(restored.effective_cpu_tap_expression(), "[target current]");
        assert_eq!(custom.flash_size_kib(), Some(64));
        assert_eq!(custom.expected_device_id.as_deref(), Some("0x410"));
        assert_eq!(
            custom.support_tier_for(ProbeKind::StLink, DeviceBackendKind::OpenOcd),
            SupportTier::Experimental
        );
        for invalid in [
            "other.cfg",
            "target/../other.cfg",
            "target/a;b.cfg",
            "target/[$x].cfg",
        ] {
            assert!(
                resolve_toolchain_target("chip", None, None, Some(invalid), &targets).is_none()
            );
        }
    }

    #[test]
    fn builtin_catalog_marks_only_verified_stm32f103_as_verified() {
        let profiles = builtin_device_profiles();
        let f103 = find_device_profile(VerifiedProfileIds::STM32F103_MD_STLINK)
            .expect("verified stm32f103 profile");
        assert_eq!(f103.support_tier, SupportTier::Verified);
        assert_eq!(f103.interface_script, "interface/stlink.cfg");
        assert_eq!(f103.target_script, "target/stm32f1x.cfg");
        assert_eq!(f103.transport, DebugTransport::Swd);
        assert_eq!(f103.flash_size_kib, Some(64));

        let f4 = find_device_profile(VerifiedProfileIds::STM32F4X_STLINK_EXPERIMENTAL)
            .expect("experimental stm32f4 profile");
        assert_eq!(f4.support_tier, SupportTier::Experimental);
        assert!(profiles.iter().all(|p| p.validate().is_ok()));
    }

    #[test]
    fn builds_openocd_flash_plan_with_windows_chinese_space_and_tcl_escaping() {
        let profile = find_device_profile(VerifiedProfileIds::STM32F103_MD_STLINK).unwrap();
        let selector = ProbeSelector::with_serial(ProbeKind::StLink, "37ff71064e57343680d91143");
        let elf = PathBuf::from(r"\\?\E:\工程 目录\stm32 [v1]\$app.elf");
        let options = FlashOptions {
            verify: true,
            reset_and_run: true,
            allow_modified_during_build: false,
            timeout_secs: 60,
        };

        let plan = build_openocd_flash_plan(&profile, &selector, &elf, &options, &[])
            .expect("valid flash plan");
        assert_eq!(
            plan.normalized_elf_path.as_deref(),
            Some("E:/工程 目录/stm32 [v1]/$app.elf")
        );
        assert!(plan.args.iter().any(|a| a == "transport select swd"));
        assert!(
            plan.args
                .iter()
                .any(|a| a == "gdb_port disabled; tcl_port disabled; telnet_port disabled")
        );
        assert!(
            plan.args
                .iter()
                .any(|a| a == "adapter serial \"37ff71064e57343680d91143\"")
        );
        assert_eq!(
            selector.match_key(),
            ProbeSelector::with_serial(ProbeKind::StLink, "37FF71064E57343680D91143").match_key()
        );
        let program_arg = plan.args.last().expect("program cmd");
        assert_eq!(
            program_arg,
            "program \"E:/工程 目录/stm32 \\[v1\\]/\\$app.elf\" \"0 elf\" verify reset exit"
        );
    }

    #[test]
    fn rejects_control_characters_in_paths_or_serials() {
        let profile = find_device_profile(VerifiedProfileIds::STM32F103_MD_STLINK).unwrap();
        let bad_selector = ProbeSelector::with_serial(ProbeKind::StLink, "ABC\nshutdown");
        let elf = PathBuf::from("E:/ok/app.elf");
        assert!(
            build_openocd_flash_plan(&profile, &bad_selector, &elf, &FlashOptions::default(), &[])
                .is_err()
        );

        let ok_selector = ProbeSelector::any(ProbeKind::StLink);
        let bad_elf = PathBuf::from("E:/bad\npath/app.elf");
        assert!(
            build_openocd_flash_plan(
                &profile,
                &ok_selector,
                &bad_elf,
                &FlashOptions::default(),
                &[]
            )
            .is_err()
        );
    }

    #[test]
    fn parses_real_openocd_stm32f103_flash_and_verify_output() {
        let sample = "\
Info : STLINK V2J46S7 (API v2) VID:PID 0483:3748
Info : Target voltage: 3.198941
Info : clock speed 950 kHz
Info : SWD DPIDR 0x1ba01477
Info : [stm32f1x.cpu] Cortex-M3 r1p1 processor detected
** Programming Started **
Info : device id = 0x00006410
Info : flash size = 64 KiB
** Programming Finished **
** Verify Started **
** Verified OK **
** Resetting Target **
shutdown command invoked";

        let parsed = parse_openocd_output(sample);
        assert_eq!(parsed.probe_firmware.as_deref(), Some("STLINK V2J46S7"));
        assert_eq!(parsed.probe_vid_pid.as_deref(), Some("0483:3748"));
        assert!((parsed.target_voltage_v.unwrap() - 3.198941).abs() < 0.001);
        assert_eq!(parsed.swd_dpidr.as_deref(), Some("0x1ba01477"));
        assert_eq!(parsed.device_id.as_deref(), Some("0x00006410"));
        assert_eq!(parsed.flash_size_kib, Some(64));
        assert!(parsed.programming_started);
        assert!(parsed.programming_finished);
        assert!(parsed.verify_started);
        assert!(parsed.verified_ok);
        assert!(parsed.reset_triggered);
        assert!(!parsed.programming_failed);
        assert!(!parsed.verify_failed);
    }

    #[test]
    fn classifies_all_required_openocd_failure_categories_accurately() {
        let cases = [
            (
                "Error: open failed\nError: libusb_open() failed with LIBUSB_ERROR_NOT_FOUND",
                FlashFailureKind::ProbeNotFound,
            ),
            (
                "Error: libusb_claim_interface() failed with LIBUSB_ERROR_BUSY",
                FlashFailureKind::ProbeBusy,
            ),
            (
                "Error: libusb_open() failed with LIBUSB_ERROR_ACCESS",
                FlashFailureKind::UsbDriverError,
            ),
            (
                "Info : STLINK V2J46S7 (API v2) VID:PID 0483:3748\nInfo : Target voltage: 0.080000\nError: init mode failed (unable to connect to the target)",
                FlashFailureKind::TargetPowerOrConfigMismatch,
            ),
            (
                "Info : STLINK V2J46S7 (API v2) VID:PID 0483:3748\nInfo : Target voltage: 3.240000\nError: init mode failed (unable to connect to the target)",
                FlashFailureKind::SwdConnectionFailed,
            ),
            (
                "Info : device id = 0x00000000\nWarn : Cannot identify target as a STM32 family.\nError: auto_probe failed",
                FlashFailureKind::FlashAlgorithmOrTargetMismatch,
            ),
            (
                "** Programming Started **\nError: error writing to flash at address 0x08000000\n** Programming Failed **",
                FlashFailureKind::ProgramWriteFailed,
            ),
            (
                "** Programming Finished **\n** Verify Started **\nError: checksum mismatch - attempting binary compare\n** Verify Failed **",
                FlashFailureKind::VerifyFailed,
            ),
            (
                "** Verified OK **\nError: Unable to reset target\n** Reset Failed **",
                FlashFailureKind::ResetFailed,
            ),
            (
                "Error: some completely unrecognized backend message",
                FlashFailureKind::Unknown,
            ),
        ];

        for (log, expected) in cases {
            let parsed = parse_openocd_output(log);
            assert_eq!(
                classify_flash_failure(log, &parsed),
                expected,
                "log was:\n{log}"
            );
        }
    }

    #[test]
    fn flash_record_rejects_future_schema_version() {
        let mut record = FlashRecord {
            schema_version: FLASH_RECORD_SCHEMA_VERSION + 1,
            record_id: "flash-1".to_string(),
            task_id: 1,
            workspace_root: PathBuf::from("E:/demo"),
            artifact_id: "art-1".to_string(),
            snapshot_elf_path: PathBuf::from("E:/cache/abc.elf"),
            elf_sha256: "abc".to_string(),
            elf_byte_len: 100,
            profile_id: VerifiedProfileIds::STM32F103_MD_STLINK.to_string(),
            profile_display_name: "STM32F103".to_string(),
            support_tier: SupportTier::Verified,
            probe_identity: ProbeIdentity {
                probe_kind: ProbeKind::StLink,
                requested_serial: None,
                firmware_version: None,
                vid_pid: None,
            },
            openocd_path: PathBuf::from("openocd.exe"),
            openocd_args: vec![],
            backend_kind: DeviceBackendKind::OpenOcd,
            chip_id: Some("stm32f103_md".to_string()),
            program_image_path: None,
            program_image_sha256: None,
            program_image_byte_len: None,
            program_image_format: None,
            program_image_base_address: None,
            started_at_ms: 10,
            finished_at_ms: 20,
            duration_ms: 10,
            status: FlashStatus::Succeeded,
            failure_kind: None,
            failure_message: None,
            program_outcome: FlashStepOutcome::Succeeded,
            verify_outcome: FlashStepOutcome::Succeeded,
            reset_outcome: FlashStepOutcome::Succeeded,
            observed_voltage_v: Some(3.2),
            observed_device_id: Some("0x00006410".to_string()),
            observed_flash_size_kib: Some(64),
            backend_log_tail: vec![],
            backend_log_truncated: false,
        };

        assert!(matches!(
            validate_flash_record(&record),
            Err(PinaraError::UnsupportedSchemaVersion { .. })
        ));
        record.schema_version = FLASH_RECORD_SCHEMA_VERSION;
        assert!(validate_flash_record(&record).is_ok());
        assert!(record.is_verified_success());
    }

    #[test]
    fn routes_openocd_cube_programmer_and_pyocd_and_enforces_stlink_maintenance_confirmation() {
        let f103 = find_target_chip("stm32f103_md").unwrap();
        let dap = ProbeSelector::with_serial(ProbeKind::CmsisDap, "0700Dap-aB");
        let stlink = ProbeSelector::with_serial(ProbeKind::StLink, "37FF71064E57343680D91143");

        // Verified triple: stm32f103_md + ST-LINK + OpenOCD
        let r_st = DeviceBackendRouter::route(
            &f103,
            &stlink,
            DeviceOperationKind::Flash,
            DeviceBackendPreference::Auto,
        )
        .unwrap();
        assert_eq!(r_st.backend, DeviceBackendKind::OpenOcd);
        assert_eq!(r_st.support_tier, SupportTier::Verified);

        // Same chip + CMSIS-DAP -> OpenOCD with Experimental tier & exact mixed-case raw_serial
        let r_dap = DeviceBackendRouter::route(
            &f103,
            &dap,
            DeviceOperationKind::Debug,
            DeviceBackendPreference::Auto,
        )
        .unwrap();
        assert_eq!(r_dap.backend, DeviceBackendKind::OpenOcd);
        assert_eq!(r_dap.support_tier, SupportTier::Experimental);
        let dbg_args = build_openocd_debug_args_for_chip(
            &f103,
            &dap,
            4321,
            Some(Path::new("C:/openocd/scripts")),
            &[],
        )
        .unwrap();
        assert!(
            dbg_args
                .windows(2)
                .any(|w| w == ["-s", "C:/openocd/scripts"])
        );
        assert!(dbg_args.contains(&"adapter serial \"0700Dap-aB\"".to_string()));
        assert!(
            dbg_args
                .iter()
                .any(|a| a.contains("stm32f1x.cpu configure -gdb-port 4321"))
        );

        // H7 family parameterizes stm32h7x.cpu0
        let h7 = find_target_chip("stm32h7x").unwrap();
        let h7_dbg = build_openocd_debug_args_for_chip(&h7, &dap, 4322, None, &[]).unwrap();
        assert!(
            h7_dbg
                .iter()
                .any(|a| a.contains("stm32h7x.cpu0 configure -gdb-port 4322"))
        );

        // New chip without OpenOCD Flash driver routes automatically to pyOCD (.FLM)
        let mut new_chip = find_target_chip("STM32H563ZITx").unwrap_or_else(|| {
            let mut c = f103.clone();
            c.chip_id = "stm32h563zi".into();
            c
        });
        new_chip.openocd_native_flash_supported = false;
        new_chip.target_script.clear();
        new_chip.pyocd_target = Some("stm32h563zitx".into());
        new_chip.pack_path = Some(PathBuf::from("E:/Packs/Keil.STM32H5xx_DFP.1.2.0.pack"));
        let r_pyocd = DeviceBackendRouter::route(
            &new_chip,
            &dap,
            DeviceOperationKind::Flash,
            DeviceBackendPreference::Auto,
        )
        .unwrap();
        assert_eq!(r_pyocd.backend, DeviceBackendKind::PyOcdPack);
        let raw_bin = ProgramImageRef {
            format: ProgramImageFormat::RawBin,
            path: Path::new("E:/out/app_signed.bin"),
            sha256: "abc",
            byte_len: 1024,
            base_address: Some(0x0800_0000),
            is_separate_from_symbols: true,
        };
        let py_args =
            build_pyocd_flash_plan(&new_chip, &dap, &raw_bin, &FlashOptions::default()).unwrap();
        assert!(py_args.windows(2).any(|w| w == ["-u", "0700Dap-aB"]));
        assert!(
            py_args
                .windows(2)
                .any(|w| w == ["--base-address", "0x08000000"])
        );

        // CubeProgrammer rejects CMSIS-DAP and refuses destructive maintenance without confirmation
        assert!(
            DeviceBackendRouter::route(
                &f103,
                &dap,
                DeviceOperationKind::Maintenance,
                DeviceBackendPreference::Auto,
            )
            .is_err()
        );
        assert!(
            build_cube_programmer_maintenance_plan(
                &f103,
                &stlink,
                StLinkMaintenanceAction::ReadDeviceInfo,
                None,
            )
            .is_ok()
        );
        assert!(
            build_cube_programmer_maintenance_plan(
                &f103,
                &stlink,
                StLinkMaintenanceAction::MassErase,
                None,
            )
            .is_err()
        );
        let observed = ObservedStLinkTarget {
            probe_serial: "37FF71064E57343680D91143".to_string(),
            device_id: "0x410".to_string(),
            device_name: Some("STM32F101/F102/F103 Medium-density".to_string()),
            flash_size_kib: Some(64),
            rdp_level: Some("RDP : 0xBB (Level 1)".to_string()),
        };
        let confirm = StLinkMaintenanceConfirmation::from_observed(
            StLinkMaintenanceAction::UnlockReadProtectionLevel0,
            &f103,
            &observed,
        )
        .unwrap();
        let rdu_args = build_cube_programmer_maintenance_plan(
            &f103,
            &stlink,
            StLinkMaintenanceAction::UnlockReadProtectionLevel0,
            Some(&confirm),
        )
        .unwrap();
        assert!(rdu_args.contains(&"-rdu".to_string()));
        assert!(rdu_args.contains(&"sn=37FF71064E57343680D91143".to_string()));
        assert!(
            !rdu_args
                .iter()
                .any(|a| a.contains("0xCC") || a == "-r" || a == "-u")
        );

        // Serial-less ST-LINK must be rejected by maintenance plan!
        assert!(
            build_cube_programmer_maintenance_plan(
                &f103,
                &ProbeSelector::any(ProbeKind::StLink),
                StLinkMaintenanceAction::ReadDeviceInfo,
                None,
            )
            .is_err()
        );
    }
}
