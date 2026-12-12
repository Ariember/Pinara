//! Pure-Rust ELF32/64 static Flash & RAM accounting, DWARF v2-v5 debug section verification,
//! Top symbol ranking with DWARF source location resolution, Keil `armlink` `Program Size` parsing,
//! linker overflow extraction, and same-target memory delta computation (`A2-01` & `D2-02`).

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use serde::{Deserialize, Serialize};

use crate::artifact::ElfDebugInfo;
use crate::diagnostics::{DiagnosticCollection, normalize_lexical_path};
use crate::flash::DeviceProfile;

/// Default maximum number of ranked symbols persisted in `FirmwareMemoryUsage::top_symbols`.
pub const DEFAULT_TOP_SYMBOLS_LIMIT: usize = 30;

/// Amber warning threshold percentage (`85%`) for Flash / RAM progress bars (`A2-02`).
pub const MEMORY_WARNING_THRESHOLD_PERCENT: u64 = 85;

/// Safety cap per decompressed DWARF section (`64 MiB`) to prevent corrupt/zip-bomb headers from OOMing.
const MAX_DECOMPRESSED_SECTION_BYTES: usize = 64 * 1024 * 1024;
/// Safety cap across all decompressed DWARF sections in a single ELF inspection (`128 MiB`).
const MAX_TOTAL_DECOMPRESSED_BYTES: usize = 128 * 1024 * 1024;
/// Upper bounds on ELF header counts and DWARF unit/DIE/line structures so malformed inputs cannot spin or OOM.
const MAX_ELF_PHDRS: u64 = 4_096;
const MAX_ELF_SECTIONS: u64 = 16_384;
const MAX_DWARF_UNITS: usize = 16_384;
const MAX_DWARF_DIE_DEPTH: usize = 256;
const MAX_DWARF_DIES_TOTAL: usize = 500_000;
const MAX_ABBREV_ENTRIES_PER_TABLE: usize = 8_192;
const MAX_ABBREV_ATTRS_PER_ENTRY: usize = 256;
const MAX_LINE_TABLE_ENTRIES: usize = 16_384;
const MAX_LINE_PROGRAM_OPS: usize = 1_000_000;
const MAX_LINE_RANGES: usize = 250_000;
const MAX_INDIRECT_FORMS: usize = 4;

const PT_LOAD: u32 = 1;
const SHT_SYMTAB: u32 = 2;
const SHT_NOBITS: u32 = 8;
const SHF_WRITE: u64 = 0x1;
const SHF_ALLOC: u64 = 0x2;
const SHF_COMPRESSED: u64 = 0x800;
const ELFCOMPRESS_ZLIB: u32 = 1;
const EM_ARM: u16 = 40;

const STT_OBJECT: u8 = 1;
const STT_FUNC: u8 = 2;
const STT_FILE: u8 = 4;
const STB_LOCAL: u8 = 0;
const SHN_UNDEF: u16 = 0;
const SHN_LORESERVE: u16 = 0xff00;

/// Physical memory class used for static Flash vs RAM residency accounting and `TargetChipSpec` memory maps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryRegionKind {
    Flash,
    Ram,
    Sram,
    CcmRam,
    ExternalFlash,
    ExternalRam,
}

impl MemoryRegionKind {
    pub const fn is_internal_ram(self) -> bool {
        matches!(self, Self::Ram | Self::Sram | Self::CcmRam)
    }
}

/// Visual alert state derived from used bytes vs capacity or explicit overflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryAlertLevel {
    Normal,
    Warning,
    Overflow,
}

/// Declared target memory region (from `TargetChipSpec`, `.pdsc`, or `.ioc`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryRegionSpec {
    pub name: String,
    pub kind: MemoryRegionKind,
    #[serde(alias = "base_address")]
    pub origin: u64,
    /// `None` when the region base address is known (e.g. `0x0800_0000`) but exact chip capacity is unknown.
    #[serde(default, alias = "size_bytes", skip_serializing_if = "Option::is_none")]
    pub capacity_bytes: Option<u64>,
}

impl MemoryRegionSpec {
    pub const fn base_address(&self) -> u64 {
        self.origin
    }

    pub fn size_bytes(&self) -> u64 {
        self.capacity_bytes.unwrap_or(0)
    }

    pub fn end_address(&self) -> u64 {
        self.origin.saturating_add(self.size_bytes())
    }

    pub fn contains_range(&self, start: u64, size: u64) -> bool {
        self.size_bytes() > 0
            && start >= self.origin
            && start.saturating_add(size) <= self.end_address()
    }
}

/// Target memory layout supplied during artifact capture.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryLayoutSpec {
    #[serde(default)]
    pub regions: Vec<MemoryRegionSpec>,
}

impl MemoryLayoutSpec {
    pub fn unknown() -> Self {
        Self::default()
    }

    /// Standard STM32 internal Flash (`0x0800_0000`) and SRAM (`0x2000_0000`) layout with known capacities.
    pub fn stm32_known(flash_bytes: u64, ram_bytes: u64) -> Self {
        Self {
            regions: vec![
                MemoryRegionSpec {
                    name: "FLASH".to_string(),
                    kind: MemoryRegionKind::Flash,
                    origin: 0x0800_0000,
                    capacity_bytes: (flash_bytes > 0).then_some(flash_bytes),
                },
                MemoryRegionSpec {
                    name: "RAM".to_string(),
                    kind: MemoryRegionKind::Ram,
                    origin: 0x2000_0000,
                    capacity_bytes: (ram_bytes > 0).then_some(ram_bytes),
                },
            ],
        }
    }

    /// Derives known or unknown-capacity STM32 internal regions from a `DeviceProfile`.
    /// Never fabricates capacities when `flash_size_kib` / `ram_size_kib` are `None`.
    pub fn from_device_profile(profile: &DeviceProfile) -> Self {
        let mut regions = Vec::new();
        let is_stm32 = profile.target_script.to_ascii_lowercase().contains("stm32")
            || profile.mcu_family.to_ascii_lowercase().contains("stm32");
        if is_stm32 || profile.flash_size_kib.is_some() {
            regions.push(MemoryRegionSpec {
                name: "FLASH".to_string(),
                kind: MemoryRegionKind::Flash,
                origin: 0x0800_0000,
                capacity_bytes: profile.flash_size_kib.map(|k| u64::from(k) * 1024),
            });
        }
        if is_stm32 || profile.ram_size_kib.is_some() {
            regions.push(MemoryRegionSpec {
                name: "RAM".to_string(),
                kind: MemoryRegionKind::Ram,
                origin: 0x2000_0000,
                capacity_bytes: profile.ram_size_kib.map(|k| u64::from(k) * 1024),
            });
        }
        Self { regions }
    }

    /// Derives declared or family-default internal memory regions from a decoupled `TargetChipSpec`.
    /// Never fabricates denominators when exact capacities are unknown (`capacity_bytes == None`).
    pub fn from_target_chip(chip: &crate::flash::TargetChipSpec) -> Self {
        if !chip.memory_regions.is_empty() {
            return Self {
                regions: chip.memory_regions.clone(),
            };
        }
        let is_stm32 = chip.target_script.to_ascii_lowercase().contains("stm32")
            || chip.chip_name.to_ascii_lowercase().starts_with("stm32");
        if !is_stm32 {
            return Self::default();
        }
        Self {
            regions: vec![
                MemoryRegionSpec {
                    name: "FLASH".to_string(),
                    kind: MemoryRegionKind::Flash,
                    origin: 0x0800_0000,
                    capacity_bytes: None,
                },
                MemoryRegionSpec {
                    name: "RAM".to_string(),
                    kind: MemoryRegionKind::Ram,
                    origin: chip.family.default_sram_base(),
                    capacity_bytes: None,
                },
            ],
        }
    }
}

/// Options controlling `analyze_elf_memory_usage`.
#[derive(Debug, Clone)]
pub struct ElfAnalyzeOptions {
    pub layout: MemoryLayoutSpec,
    pub workspace_root: Option<PathBuf>,
    pub build_directory: Option<PathBuf>,
    pub build_output: Option<String>,
    pub top_symbols_limit: usize,
}

impl Default for ElfAnalyzeOptions {
    fn default() -> Self {
        Self {
            layout: MemoryLayoutSpec::default(),
            workspace_root: None,
            build_directory: None,
            build_output: None,
            top_symbols_limit: DEFAULT_TOP_SYMBOLS_LIMIT,
        }
    }
}

/// Where an `SHF_ALLOC` section resides statically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionResidencyKind {
    /// Code / RO-data / vector table: LMA in Flash, VMA in Flash.
    FlashOnly,
    /// Initialized RW data or RAM-copied function (`.data`, `RW_IRAM1`, `.RamFunc`):
    /// ROM init image at LMA in Flash AND runtime bytes at VMA in RAM.
    FlashAndRam,
    /// Zero-init / no-init RAM (`.bss`, `ZI`, `.noinit`, static `.stack`/`.heap`): 0 Flash bytes, VMA in RAM.
    RamOnly,
    /// External Flash (`0x6000_0000..=0x9FFF_FFFF` or declared `ExternalFlash`).
    ExternalFlash,
    /// Unmapped / custom scatter address outside known internal Flash/RAM.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElfSectionUsage {
    pub name: String,
    pub vma: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lma: Option<u64>,
    pub size_bytes: u64,
    pub flash_bytes: u64,
    pub ram_bytes: u64,
    pub residency: SectionResidencyKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_region: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ram_region: Option<String>,
    pub is_static_stack_or_heap: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegionMemoryUsage {
    pub name: String,
    pub kind: MemoryRegionKind,
    pub origin: u64,
    pub used_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overflow_bytes: Option<u64>,
}

impl RegionMemoryUsage {
    pub fn usage_ratio(&self) -> Option<f64> {
        let cap = self.capacity_bytes.filter(|&c| c > 0)?;
        if self.overflow_bytes.is_some_and(|ov| ov > 0) && self.used_bytes <= cap {
            return None;
        }
        Some(self.used_bytes as f64 / cap as f64)
    }

    pub fn usage_percent(&self) -> Option<f64> {
        self.usage_ratio().map(|r| r * 100.0)
    }

    pub fn alert_level(&self) -> MemoryAlertLevel {
        compute_alert_level(self.used_bytes, self.capacity_bytes, self.overflow_bytes)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElfSymbolKind {
    Function,
    Object,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolSourceLocation {
    pub file: PathBuf,
    /// True when `file` was verified on disk during background artifact capture.
    #[serde(default)]
    pub path_exists: bool,
    /// 1-based line number from DWARF (`None` when only translation-unit `STT_FILE` hint is known).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElfSymbolUsage {
    pub name: String,
    pub kind: ElfSymbolKind,
    pub section_name: String,
    pub address: u64,
    pub size_bytes: u64,
    pub flash_bytes: u64,
    pub ram_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SymbolSourceLocation>,
}

/// Keil `armlink` `Program Size: Code=<c> RO-data=<ro> RW-data=<rw> ZI-data=<zi>` summary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArmlinkProgramSize {
    pub code: u64,
    pub ro_data: u64,
    pub rw_data: u64,
    pub zi_data: u64,
}

impl ArmlinkProgramSize {
    /// `Flash ≈ Code + RO-data + RW-data`
    pub const fn approx_flash_bytes(&self) -> u64 {
        self.code
            .saturating_add(self.ro_data)
            .saturating_add(self.rw_data)
    }

    /// `RAM = RW-data + ZI-data`
    pub const fn ram_bytes(&self) -> u64 {
        self.rw_data.saturating_add(self.zi_data)
    }
}

/// Byte delta relative to the previous successful build of the exact same target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryUsageDelta {
    pub baseline_artifact_id: String,
    pub flash_delta_bytes: i64,
    pub ram_delta_bytes: i64,
}

/// Linker memory overflow facts extracted from failed GNU `ld` or Keil `armlink` output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkerOverflowReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overflow_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempted_size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_bytes: Option<u64>,
    pub raw_line: String,
}

/// Static Flash & RAM usage summary persisted on `BuildArtifact` (`A2-01`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirmwareMemoryUsage {
    pub flash_used_bytes: u64,
    /// `Some` ONLY when a single internal Flash denominator is known and no external/unmapped load region invalidates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_capacity_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_overflow_bytes: Option<u64>,

    pub ram_used_bytes: u64,
    /// `Some` ONLY when a single contiguous RAM denominator is known (never fabricated for unknown or discrete `SRAM1 + CCMRAM`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ram_capacity_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ram_overflow_bytes: Option<u64>,

    /// Static `.stack` / `.heap` / `._user_heap_stack` / `STACK` / `HEAP` reservation included in `ram_used_bytes`.
    pub static_stack_heap_bytes: u64,

    #[serde(default)]
    pub regions: Vec<RegionMemoryUsage>,
    pub has_discrete_ram_regions: bool,
    pub has_external_flash_regions: bool,
    pub has_unmapped_regions: bool,
    /// True when two or more `PT_LOAD` Flash ranges strictly overlap in physical LMA space.
    #[serde(default)]
    pub has_flash_lma_overlap: bool,
    /// True when two or more resident RAM sections strictly overlap in VMA space (e.g. `OVERLAY`, deduplicated).
    #[serde(default)]
    pub has_ram_vma_overlap: bool,
    pub load_segment_count: u32,

    #[serde(default)]
    pub sections: Vec<ElfSectionUsage>,
    #[serde(default)]
    pub top_symbols: Vec<ElfSymbolUsage>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub armlink_program_size: Option<ArmlinkProgramSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<MemoryUsageDelta>,
}

impl FirmwareMemoryUsage {
    pub fn flash_ratio(&self) -> Option<f64> {
        let cap = self.flash_capacity_bytes.filter(|&c| c > 0)?;
        if self.flash_overflow_bytes.is_some_and(|ov| ov > 0) && self.flash_used_bytes <= cap {
            return None;
        }
        Some(self.flash_used_bytes as f64 / cap as f64)
    }

    pub fn flash_percent(&self) -> Option<f64> {
        self.flash_ratio().map(|r| r * 100.0)
    }

    pub fn ram_ratio(&self) -> Option<f64> {
        let cap = self.ram_capacity_bytes.filter(|&c| c > 0)?;
        if self.ram_overflow_bytes.is_some_and(|ov| ov > 0) && self.ram_used_bytes <= cap {
            return None;
        }
        Some(self.ram_used_bytes as f64 / cap as f64)
    }

    pub fn ram_percent(&self) -> Option<f64> {
        self.ram_ratio().map(|r| r * 100.0)
    }

    pub fn flash_alert(&self) -> MemoryAlertLevel {
        compute_alert_level(
            self.flash_used_bytes,
            self.flash_capacity_bytes,
            self.flash_overflow_bytes,
        )
    }

    pub fn ram_alert(&self) -> MemoryAlertLevel {
        compute_alert_level(
            self.ram_used_bytes,
            self.ram_capacity_bytes,
            self.ram_overflow_bytes,
        )
    }

    pub fn discrete_ram_regions(&self) -> Vec<&RegionMemoryUsage> {
        self.regions
            .iter()
            .filter(|r| {
                r.kind.is_internal_ram() && (r.used_bytes > 0 || r.capacity_bytes.is_some())
            })
            .collect()
    }

    /// Resolves `top_symbols` source paths against `build_dir` and `workspace_root` using a caller-supplied
    /// file-existence predicate (keeping `pinara-core` free of direct filesystem I/O).
    pub fn resolve_symbol_paths<F>(
        &mut self,
        workspace_root: Option<&Path>,
        build_dir: Option<&Path>,
        mut is_file: F,
    ) where
        F: FnMut(&Path) -> bool,
    {
        for sym in &mut self.top_symbols {
            let Some(loc) = sym.source.as_mut() else {
                continue;
            };
            let raw_str = loc.file.to_string_lossy().into_owned();
            let (resolved, exists) =
                resolve_symbol_path_with(&raw_str, workspace_root, build_dir, &mut is_file);
            loc.file = resolved;
            loc.path_exists = exists;
        }
    }
}

pub fn compute_alert_level(
    used_bytes: u64,
    capacity_bytes: Option<u64>,
    overflow_bytes: Option<u64>,
) -> MemoryAlertLevel {
    if overflow_bytes.is_some_and(|b| b > 0) || capacity_bytes.is_some_and(|cap| used_bytes > cap) {
        return MemoryAlertLevel::Overflow;
    }
    if let Some(cap) = capacity_bytes
        && cap > 0
        && u128::from(used_bytes) * 100
            >= u128::from(cap) * u128::from(MEMORY_WARNING_THRESHOLD_PERCENT)
    {
        return MemoryAlertLevel::Warning;
    }
    MemoryAlertLevel::Normal
}

/// Computes `current - previous` Flash and RAM deltas for two successful builds of the same target.
pub fn compute_memory_delta(
    baseline_artifact_id: impl Into<String>,
    previous: &FirmwareMemoryUsage,
    current: &FirmwareMemoryUsage,
) -> MemoryUsageDelta {
    let diff = |cur: u64, prev: u64| -> i64 {
        let delta = i128::from(cur) - i128::from(prev);
        delta.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
    };
    MemoryUsageDelta {
        baseline_artifact_id: baseline_artifact_id.into(),
        flash_delta_bytes: diff(current.flash_used_bytes, previous.flash_used_bytes),
        ram_delta_bytes: diff(current.ram_used_bytes, previous.ram_used_bytes),
    }
}

/// Formats a byte count cleanly for UI badges & labels (`820 B`, `38.4 KiB`, `1.25 MiB`).
pub fn format_memory_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / KIB)
    } else {
        format!("{:.2} MiB", bytes as f64 / MIB)
    }
}

/// Formats a signed byte delta (`+128 B`, `-1.5 KiB`, `0 B`).
pub fn format_memory_delta(delta_bytes: i64) -> String {
    if delta_bytes == 0 {
        return "0 B".to_string();
    }
    let abs = delta_bytes.unsigned_abs();
    let sign = if delta_bytes > 0 { '+' } else { '-' };
    if abs < 1024 {
        format!("{sign}{abs} B")
    } else {
        format!("{sign}{} ({sign}{abs} B)", format_memory_bytes(abs))
    }
}

/// Parses Keil `armlink` `Program Size: Code=<c> RO-data=<ro> RW-data=<rw> ZI-data=<zi>` from build output.
/// Returns the last matching line when multiple link steps appear in a build log.
pub fn parse_armlink_program_size(text: &str) -> Option<ArmlinkProgramSize> {
    let mut latest = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        let Some(idx) = line.find("Program Size:") else {
            continue;
        };
        let body = line[idx + "Program Size:".len()..].trim();
        let mut code = None;
        let mut ro_data = None;
        let mut rw_data = None;
        let mut zi_data = None;
        for token in body.split_whitespace() {
            if let Some(val) = token.strip_prefix("Code=") {
                code = parse_leading_u64(val);
            } else if let Some(val) = token.strip_prefix("RO-data=") {
                ro_data = parse_leading_u64(val);
            } else if let Some(val) = token.strip_prefix("RW-data=") {
                rw_data = parse_leading_u64(val);
            } else if let Some(val) = token.strip_prefix("ZI-data=") {
                zi_data = parse_leading_u64(val);
            }
        }
        if let (Some(code), Some(ro_data), Some(rw_data), Some(zi_data)) =
            (code, ro_data, rw_data, zi_data)
        {
            latest = Some(ArmlinkProgramSize {
                code,
                ro_data,
                rw_data,
                zi_data,
            });
        }
    }
    latest
}

/// Extracts linker memory overflow facts from structured diagnostics and raw GNU `ld` / Keil `armlink` logs.
pub fn extract_linker_overflows(
    diagnostics: &DiagnosticCollection,
    raw_output: &str,
) -> Vec<LinkerOverflowReport> {
    let mut reports = Vec::new();

    for diag in &diagnostics.items {
        if let Some(ov) = &diag.memory_overflow {
            let raw_line = ov
                .raw_lines
                .last()
                .cloned()
                .unwrap_or_else(|| diag.message.clone());
            push_unique_overflow(
                &mut reports,
                LinkerOverflowReport {
                    region: ov.region.clone(),
                    section: ov.section.clone(),
                    overflow_bytes: ov.overflow_bytes,
                    attempted_size_bytes: None,
                    limit_bytes: None,
                    raw_line,
                },
            );
        }
    }

    let mut pending_l6406_section: Option<String> = None;
    for raw_line in raw_output.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // GNU ld raw fallback: `region `FLASH' overflowed by 4096 bytes`
        if let Some((region, overflow_bytes)) = parse_gnu_ld_overflow_line(trimmed) {
            if let Some(existing) = reports.iter_mut().find(|r| {
                r.region.as_deref() == Some(region.as_str()) && r.overflow_bytes.is_none()
            }) {
                existing.overflow_bytes = Some(overflow_bytes);
            } else {
                push_unique_overflow(
                    &mut reports,
                    LinkerOverflowReport {
                        region: Some(region),
                        section: None,
                        overflow_bytes: Some(overflow_bytes),
                        attempted_size_bytes: None,
                        limit_bytes: None,
                        raw_line: trimmed.to_string(),
                    },
                );
            }
            continue;
        }

        // Keil armlink L6220E:
        // `Error: L6220E: Load region LR_IROM1 size (70000 bytes) exceeds limit (65536 bytes).`
        // `Error: L6220E: Execution region RW_IRAM1 size (24576 bytes) exceeds limit (20480 bytes).`
        if trimmed.contains("L6220E:")
            && let Some(rep) = parse_armlink_l6220e(trimmed)
        {
            push_unique_overflow(&mut reports, rep);
            continue;
        }

        // Keil armlink L6406E + optional following L6407E:
        // `Error: L6406E: No space in execution regions with .ANY selector matching main.o(.bss.huge_buf).`
        // `Error: L6407E: Sections of aggregate size 0x8000 bytes could not fit into .ANY selector(s).`
        if let Some(idx) = trimmed.find("L6406E:") {
            let after = trimmed[idx + "L6406E:".len()..].trim();
            let section = after.rfind('(').and_then(|open| {
                let rest = &after[open + 1..];
                let close = rest.find(')')?;
                let tok = rest[..close].trim();
                (!tok.is_empty()).then(|| tok.to_string())
            });
            pending_l6406_section = section.clone();
            push_unique_overflow(
                &mut reports,
                LinkerOverflowReport {
                    region: None,
                    section,
                    overflow_bytes: None,
                    attempted_size_bytes: None,
                    limit_bytes: None,
                    raw_line: trimmed.to_string(),
                },
            );
            continue;
        }

        if let Some(idx) = trimmed.find("L6407E:") {
            let after = trimmed[idx + "L6407E:".len()..].trim();
            let unplaced = parse_hex_or_dec_after(after, "aggregate size ");
            if let Some(last) = reports
                .iter_mut()
                .rev()
                .find(|r| r.raw_line.contains("L6406E:"))
                && last.overflow_bytes.is_none()
            {
                last.overflow_bytes = unplaced;
            } else {
                push_unique_overflow(
                    &mut reports,
                    LinkerOverflowReport {
                        region: None,
                        section: pending_l6406_section.take(),
                        overflow_bytes: unplaced,
                        attempted_size_bytes: unplaced,
                        limit_bytes: None,
                        raw_line: trimmed.to_string(),
                    },
                );
            }
        }
    }

    reports
}

fn push_unique_overflow(out: &mut Vec<LinkerOverflowReport>, candidate: LinkerOverflowReport) {
    let dup = out.iter().any(|r| {
        r.region == candidate.region
            && r.overflow_bytes == candidate.overflow_bytes
            && (r.section == candidate.section || candidate.section.is_none())
    });
    if !dup {
        out.push(candidate);
    }
}

fn parse_gnu_ld_overflow_line(line: &str) -> Option<(String, u64)> {
    let lower = line.to_ascii_lowercase();
    let reg_idx = lower.find("region ")?;
    let ov_idx = lower.find(" overflowed by ")?;
    if ov_idx <= reg_idx {
        return None;
    }
    let raw_region = line[reg_idx + "region ".len()..ov_idx]
        .trim()
        .trim_matches(['`', '\'', '"']);
    if raw_region.is_empty() {
        return None;
    }
    let after = line[ov_idx + " overflowed by ".len()..].trim_start();
    let bytes = parse_leading_u64(after)?;
    Some((raw_region.to_string(), bytes))
}

fn parse_armlink_l6220e(line: &str) -> Option<LinkerOverflowReport> {
    let idx = line.find("L6220E:")?;
    let body = line[idx + "L6220E:".len()..].trim();
    let reg_after = body
        .strip_prefix("Load region ")
        .or_else(|| body.strip_prefix("Execution region "))?;
    let size_kw = reg_after.find(" size (")?;
    let region = reg_after[..size_kw].trim().to_string();
    let after_size = &reg_after[size_kw + " size (".len()..];
    let attempted = parse_leading_u64(after_size)?;
    let limit_kw = after_size.find("exceeds limit (")?;
    let after_limit = &after_size[limit_kw + "exceeds limit (".len()..];
    let limit = parse_leading_u64(after_limit)?;
    Some(LinkerOverflowReport {
        region: (!region.is_empty()).then_some(region),
        section: None,
        overflow_bytes: attempted.checked_sub(limit).filter(|&d| d > 0),
        attempted_size_bytes: Some(attempted),
        limit_bytes: Some(limit),
        raw_line: line.to_string(),
    })
}

fn parse_hex_or_dec_after(haystack: &str, marker: &str) -> Option<u64> {
    let idx = haystack.find(marker)?;
    let rest = haystack[idx + marker.len()..].trim_start();
    if let Some(hex) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
        let len = hex.bytes().take_while(|b| b.is_ascii_hexdigit()).count();
        (len > 0).then(|| u64::from_str_radix(&hex[..len], 16).ok())?
    } else {
        parse_leading_u64(rest)
    }
}

fn parse_leading_u64(s: &str) -> Option<u64> {
    let len = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if len == 0 {
        return None;
    }
    s[..len].parse::<u64>().ok()
}

// ============================================================================
// Internal ELF32/64 Binary Reader
// ============================================================================

#[derive(Clone, Copy)]
struct ElfView<'a> {
    bytes: &'a [u8],
    is64: bool,
    le: bool,
    machine: u16,
}

#[derive(Clone, Debug)]
struct RawPhdr {
    p_type: u32,
    p_flags: u32,
    p_offset: u64,
    p_vaddr: u64,
    p_paddr: u64,
    p_filesz: u64,
    p_memsz: u64,
}

#[derive(Clone, Debug)]
struct RawShdr<'a> {
    name: Vec<u8>,
    sh_type: u32,
    sh_flags: u64,
    sh_addr: u64,
    sh_offset: u64,
    sh_size: u64,
    sh_link: u32,
    sh_entsize: u64,
    data: &'a [u8],
}

impl<'a> ElfView<'a> {
    fn parse(bytes: &'a [u8]) -> Option<Self> {
        if bytes.len() < 0x34 || &bytes[..4] != b"\x7fELF" {
            return None;
        }
        let is64 = match bytes[4] {
            1 => false,
            2 => true,
            _ => return None,
        };
        if is64 && bytes.len() < 0x40 {
            return None;
        }
        let le = match bytes[5] {
            1 => true,
            2 => false,
            _ => return None,
        };
        let machine = rd_int(bytes, le, 0x12, 2)? as u16;
        Some(Self {
            bytes,
            is64,
            le,
            machine,
        })
    }

    fn rd(&self, off: usize, len: usize) -> Option<u64> {
        rd_int(self.bytes, self.le, off, len)
    }

    fn program_headers(&self) -> Option<Vec<RawPhdr>> {
        let (phoff, phentsize, phnum) = if self.is64 {
            (self.rd(0x20, 8)?, self.rd(0x36, 2)?, self.rd(0x38, 2)?)
        } else {
            (self.rd(0x1C, 4)?, self.rd(0x2A, 2)?, self.rd(0x2C, 2)?)
        };
        if phoff == 0 || phnum == 0 {
            return Some(Vec::new());
        }
        let min_ent = if self.is64 { 0x38 } else { 0x20 };
        if phentsize < min_ent || phnum > MAX_ELF_PHDRS {
            return None;
        }
        let mut out = Vec::with_capacity((phnum as usize).min(64));
        for idx in 0..phnum {
            let base = usize::try_from(phoff.checked_add(idx.checked_mul(phentsize)?)?).ok()?;
            let (p_type, p_flags, p_offset, p_vaddr, p_paddr, p_filesz, p_memsz) = if self.is64 {
                (
                    self.rd(base, 4)? as u32,
                    self.rd(base + 0x04, 4)? as u32,
                    self.rd(base + 0x08, 8)?,
                    self.rd(base + 0x10, 8)?,
                    self.rd(base + 0x18, 8)?,
                    self.rd(base + 0x20, 8)?,
                    self.rd(base + 0x28, 8)?,
                )
            } else {
                (
                    self.rd(base, 4)? as u32,
                    self.rd(base + 0x18, 4)? as u32,
                    self.rd(base + 0x04, 4)?,
                    self.rd(base + 0x08, 4)?,
                    self.rd(base + 0x0C, 4)?,
                    self.rd(base + 0x10, 4)?,
                    self.rd(base + 0x14, 4)?,
                )
            };
            out.push(RawPhdr {
                p_type,
                p_flags,
                p_offset,
                p_vaddr,
                p_paddr,
                p_filesz,
                p_memsz,
            });
        }
        Some(out)
    }

    fn section_headers(&self) -> Option<Vec<RawShdr<'a>>> {
        let (shoff, shentsize, shnum, shstrndx) = if self.is64 {
            (
                self.rd(0x28, 8)?,
                self.rd(0x3A, 2)?,
                self.rd(0x3C, 2)?,
                self.rd(0x3E, 2)?,
            )
        } else {
            (
                self.rd(0x20, 4)?,
                self.rd(0x2E, 2)?,
                self.rd(0x30, 2)?,
                self.rd(0x32, 2)?,
            )
        };
        if shoff == 0 || shnum == 0 || shstrndx >= shnum {
            return None;
        }
        let min_ent = if self.is64 { 0x40 } else { 0x28 };
        if shentsize < min_ent || shnum > MAX_ELF_SECTIONS {
            return None;
        }
        let read_entry = |idx: u64| -> Option<(u32, RawShdr<'a>)> {
            let base = usize::try_from(shoff.checked_add(idx.checked_mul(shentsize)?)?).ok()?;
            let (name_off, sh_type, sh_flags, sh_addr, sh_offset, sh_size, sh_link, sh_entsize) =
                if self.is64 {
                    (
                        self.rd(base, 4)? as u32,
                        self.rd(base + 0x04, 4)? as u32,
                        self.rd(base + 0x08, 8)?,
                        self.rd(base + 0x10, 8)?,
                        self.rd(base + 0x18, 8)?,
                        self.rd(base + 0x20, 8)?,
                        self.rd(base + 0x28, 4)? as u32,
                        self.rd(base + 0x38, 8)?,
                    )
                } else {
                    (
                        self.rd(base, 4)? as u32,
                        self.rd(base + 0x04, 4)? as u32,
                        self.rd(base + 0x08, 4)?,
                        self.rd(base + 0x0C, 4)?,
                        self.rd(base + 0x10, 4)?,
                        self.rd(base + 0x14, 4)?,
                        self.rd(base + 0x18, 4)? as u32,
                        self.rd(base + 0x24, 4)?,
                    )
                };
            let data = if sh_type == SHT_NOBITS || sh_type == 0 {
                &[][..]
            } else {
                let off = usize::try_from(sh_offset).ok()?;
                let size = usize::try_from(sh_size).ok()?;
                self.bytes.get(off..off.checked_add(size)?)?
            };
            Some((
                name_off,
                RawShdr {
                    name: Vec::new(),
                    sh_type,
                    sh_flags,
                    sh_addr,
                    sh_offset,
                    sh_size,
                    sh_link,
                    sh_entsize,
                    data,
                },
            ))
        };

        let (_, strtab_sh) = read_entry(shstrndx)?;
        let strtab = strtab_sh.data;
        let mut out = Vec::with_capacity((shnum as usize).min(256));
        for idx in 0..shnum {
            let (name_off, mut sh) = read_entry(idx)?;
            sh.name = cstr_at(strtab, name_off as usize)
                .unwrap_or_default()
                .to_vec();
            out.push(sh);
        }
        Some(out)
    }
}

fn rd_int(bytes: &[u8], le: bool, off: usize, len: usize) -> Option<u64> {
    let s = bytes.get(off..off.checked_add(len)?)?;
    let mut v = 0u64;
    for i in 0..len {
        let b = if le { s[len - 1 - i] } else { s[i] };
        v = (v << 8) | u64::from(b);
    }
    Some(v)
}

fn cstr_at(buf: &[u8], offset: usize) -> Option<&[u8]> {
    let tail = buf.get(offset..)?;
    Some(tail.split(|&b| b == 0).next().unwrap_or(tail))
}

/// Decodes DWARF / symbol-table strings emitted by Windows toolchains (UTF-8 first, falling back
/// to GB18030/CP936 for MinGW `arm-none-eabi-gcc` and Keil `armcc`/`armclang` Chinese paths).
fn decode_dwarf_bytes(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => encoding_rs::GB18030
            .decode_without_bom_handling(bytes)
            .0
            .into_owned(),
    }
}

/// Strictly decodes `bytes` as GB18030 / CP936 without replacement characters.
/// Used as a secondary filesystem-probed candidate when a CP936 byte sequence (such as `目录` =
/// `C4 BF C2 BC`) is also accidentally valid UTF-8 (`Ŀ¼`).
pub fn decode_gb18030_strict(bytes: &[u8]) -> Option<String> {
    let (cow, had_errors) = encoding_rs::GB18030.decode_without_bom_handling(bytes);
    (!had_errors).then(|| cow.into_owned())
}

// ============================================================================
// Debug Section Decompression (`SHF_COMPRESSED` + `.zdebug_*`, RFC1950/1951)
// ============================================================================

enum DecodedDebugSection<'a> {
    Ready(Cow<'a, [u8]>, bool),
    UnsupportedOrCorruptCompression,
}

fn decode_debug_section<'a>(
    elf: &ElfView<'a>,
    sh: &RawShdr<'a>,
    remaining_budget: &mut usize,
) -> DecodedDebugSection<'a> {
    let is_zdebug = sh.name.starts_with(b".zdebug_");
    let is_shf_compressed = (sh.sh_flags & SHF_COMPRESSED) != 0;
    if !is_zdebug && !is_shf_compressed {
        return DecodedDebugSection::Ready(Cow::Borrowed(sh.data), false);
    }

    let (expected_len, payload) = if is_shf_compressed {
        let hdr_len = if elf.is64 { 24 } else { 12 };
        if sh.data.len() < hdr_len {
            return DecodedDebugSection::UnsupportedOrCorruptCompression;
        }
        let Some(ch_type) = rd_int(sh.data, elf.le, 0, 4).map(|v| v as u32) else {
            return DecodedDebugSection::UnsupportedOrCorruptCompression;
        };
        if ch_type != ELFCOMPRESS_ZLIB {
            return DecodedDebugSection::UnsupportedOrCorruptCompression;
        }
        let raw_size = if elf.is64 {
            rd_int(sh.data, elf.le, 8, 8)
        } else {
            rd_int(sh.data, elf.le, 4, 4)
        };
        let Some(expected) = raw_size.and_then(|v| usize::try_from(v).ok()) else {
            return DecodedDebugSection::UnsupportedOrCorruptCompression;
        };
        (expected, &sh.data[hdr_len..])
    } else {
        if sh.data.len() < 12 || &sh.data[..4] != b"ZLIB" {
            return DecodedDebugSection::UnsupportedOrCorruptCompression;
        }
        let Some(expected) = rd_int(sh.data, false, 4, 8).and_then(|v| usize::try_from(v).ok())
        else {
            return DecodedDebugSection::UnsupportedOrCorruptCompression;
        };
        (expected, &sh.data[12..])
    };

    if expected_len > MAX_DECOMPRESSED_SECTION_BYTES || expected_len > *remaining_budget {
        return DecodedDebugSection::UnsupportedOrCorruptCompression;
    }
    let Some(decompressed) = zlib_decompress_bounded(payload, expected_len) else {
        return DecodedDebugSection::UnsupportedOrCorruptCompression;
    };
    *remaining_budget = remaining_budget.saturating_sub(decompressed.len());
    DecodedDebugSection::Ready(Cow::Owned(decompressed), true)
}

fn canonical_debug_name(raw: &[u8]) -> Option<&'static str> {
    match raw {
        b".debug_info" | b".zdebug_info" => Some(".debug_info"),
        b".debug_line" | b".zdebug_line" => Some(".debug_line"),
        b".debug_abbrev" | b".zdebug_abbrev" => Some(".debug_abbrev"),
        b".debug_str" | b".zdebug_str" => Some(".debug_str"),
        b".debug_line_str" | b".zdebug_line_str" => Some(".debug_line_str"),
        b".debug_str_offsets" | b".zdebug_str_offsets" => Some(".debug_str_offsets"),
        b".debug_addr" | b".zdebug_addr" => Some(".debug_addr"),
        _ => None,
    }
}

fn is_any_debug_section_name(raw: &[u8]) -> bool {
    raw.starts_with(b".debug_") || raw.starts_with(b".zdebug_")
}

/// Bounded RFC 1950 (zlib) decompressor backed by locked `flate2` (`miniz_oxide`),
/// enforcing `expected_len` cap, early zip-bomb cutoff, and Adler-32 trailer verification.
fn zlib_decompress_bounded(input: &[u8], expected_len: usize) -> Option<Vec<u8>> {
    if input.len() < 6 || expected_len > MAX_DECOMPRESSED_SECTION_BYTES {
        return None;
    }
    let limit = (expected_len as u64).checked_add(1)?;
    let mut decoder = flate2::read::ZlibDecoder::new(input).take(limit);
    let init_cap = expected_len
        .min(input.len().saturating_mul(4))
        .min(64 * 1024);
    let mut out = Vec::with_capacity(init_cap);
    decoder.read_to_end(&mut out).ok()?;
    (out.len() == expected_len).then_some(out)
}

// ============================================================================
// DWARF v2-v5 Inspection & Source Location Resolver (`D2-02` + `A2-01`)
// ============================================================================

#[derive(Default)]
struct DwarfSections<'a> {
    debug_info: Option<Cow<'a, [u8]>>,
    debug_line: Option<Cow<'a, [u8]>>,
    debug_abbrev: Option<Cow<'a, [u8]>>,
    debug_str: Option<Cow<'a, [u8]>>,
    debug_line_str: Option<Cow<'a, [u8]>>,
    debug_str_offsets: Option<Cow<'a, [u8]>>,
    debug_addr: Option<Cow<'a, [u8]>>,
}

#[derive(Default)]
struct DwarfSymbolMap {
    by_addr: HashMap<u64, (PathBuf, Option<u32>)>,
    by_name: HashMap<String, (PathBuf, Option<u32>)>,
    line_ranges: Vec<(u64, u64, PathBuf, u32)>,
}

impl DwarfSymbolMap {
    fn record_addr(&mut self, addr: u64, path: PathBuf, line: Option<u32>) {
        match self.by_addr.get_mut(&addr) {
            Some(existing) => {
                if existing.1.is_none() && line.is_some() {
                    *existing = (path, line);
                }
            }
            None => {
                self.by_addr.insert(addr, (path, line));
            }
        }
    }

    fn record_name(&mut self, name: String, path: PathBuf, line: Option<u32>) {
        match self.by_name.get_mut(&name) {
            Some(existing) => {
                if existing.1.is_none() && line.is_some() {
                    *existing = (path, line);
                }
            }
            None => {
                self.by_name.insert(name, (path, line));
            }
        }
    }

    fn resolve(
        &self,
        addr: u64,
        name: &str,
        kind: ElfSymbolKind,
    ) -> Option<(PathBuf, Option<u32>)> {
        let mut file_only_fallback: Option<PathBuf> = None;
        if let Some((path, line)) = self.by_addr.get(&addr) {
            if line.is_some() {
                return Some((path.clone(), *line));
            }
            file_only_fallback = Some(path.clone());
        }
        if let Some((path, line)) = self.by_name.get(name) {
            if line.is_some() {
                return Some((path.clone(), *line));
            }
            if file_only_fallback.is_none() {
                file_only_fallback = Some(path.clone());
            }
        }
        if kind == ElfSymbolKind::Function {
            let idx = self
                .line_ranges
                .partition_point(|&(start, _, _, _)| start <= addr);
            if idx > 0 {
                let (start, end, ref path, line) = self.line_ranges[idx - 1];
                if addr >= start && addr < end {
                    return Some((path.clone(), Some(line)));
                }
            }
            // Fallback when symbol alignment padding precedes first line-table instruction by <= 8 bytes.
            if let Some(&(start, _, ref path, line)) = self.line_ranges.get(idx)
                && start.saturating_sub(addr) <= 8
            {
                return Some((path.clone(), Some(line)));
            }
        }
        file_only_fallback.map(|p| (p, None))
    }
}

/// Reliably inspects ELF debug sections for DWARF v2-v5 CU headers, `.debug_line` headers,
/// `SHF_COMPRESSED` / `.zdebug_*` compression, and split-DWARF references (`D2-02`).
pub fn inspect_elf_debug_info(bytes: &[u8]) -> ElfDebugInfo {
    let (info, _) = inspect_dwarf_internal(bytes, false);
    info
}

fn inspect_dwarf_internal(bytes: &[u8], collect_symbols: bool) -> (ElfDebugInfo, DwarfSymbolMap) {
    let mut info = ElfDebugInfo::default();
    let mut sym_map = DwarfSymbolMap::default();
    let Some(elf) = ElfView::parse(bytes) else {
        return (info, sym_map);
    };
    let Some(sections) = elf.section_headers() else {
        return (info, sym_map);
    };
    info.sections_parsed = true;

    let mut budget = MAX_TOTAL_DECOMPRESSED_BYTES;
    let mut dwarf = DwarfSections::default();

    for sh in &sections {
        if sh.sh_type == SHT_SYMTAB || sh.name.as_slice() == b".symtab" {
            info.has_symtab = true;
        }
        if sh.name.as_slice() == b".gnu_debuglink" || sh.name.ends_with(b".dwo") {
            info.split_debug_reference = true;
        }
        let is_debug = is_any_debug_section_name(&sh.name);
        let is_compressed_sh =
            is_debug && ((sh.sh_flags & SHF_COMPRESSED) != 0 || sh.name.starts_with(b".zdebug_"));
        if is_compressed_sh {
            info.has_compressed_debug = true;
        }
        let Some(canon) = canonical_debug_name(&sh.name) else {
            if is_compressed_sh
                && matches!(
                    decode_debug_section(&elf, sh, &mut budget),
                    DecodedDebugSection::UnsupportedOrCorruptCompression
                )
            {
                info.unsupported_compression = true;
            }
            continue;
        };
        match decode_debug_section(&elf, sh, &mut budget) {
            DecodedDebugSection::Ready(data, was_compressed) => {
                if was_compressed {
                    info.has_compressed_debug = true;
                }
                match canon {
                    ".debug_info" => dwarf.debug_info = Some(data),
                    ".debug_line" => dwarf.debug_line = Some(data),
                    ".debug_abbrev" => dwarf.debug_abbrev = Some(data),
                    ".debug_str" => {
                        if data.windows(5).any(|w| w == b".dwo\0") {
                            info.split_debug_reference = true;
                        }
                        dwarf.debug_str = Some(data);
                    }
                    ".debug_line_str" => {
                        if data.windows(5).any(|w| w == b".dwo\0") {
                            info.split_debug_reference = true;
                        }
                        dwarf.debug_line_str = Some(data);
                    }
                    ".debug_str_offsets" => dwarf.debug_str_offsets = Some(data),
                    ".debug_addr" => dwarf.debug_addr = Some(data),
                    _ => {}
                }
            }
            DecodedDebugSection::UnsupportedOrCorruptCompression => {
                info.has_compressed_debug = true;
                info.unsupported_compression = true;
            }
        }
    }

    let mut line_tables_by_offset: HashMap<usize, ParsedLineTable> = HashMap::new();
    if let Some(line_bytes) = dwarf.debug_line.as_deref() {
        info.has_debug_line = parse_all_debug_line_units(
            line_bytes,
            elf.le,
            &dwarf,
            collect_symbols,
            &mut line_tables_by_offset,
        );
    }

    if let Some(info_bytes) = dwarf.debug_info.as_deref() {
        let parsed = parse_debug_info_units(
            info_bytes,
            elf.le,
            &dwarf,
            &mut line_tables_by_offset,
            collect_symbols,
            &mut info,
            &mut sym_map,
        );
        info.has_debug_info = parsed;
    }

    if collect_symbols {
        for table in line_tables_by_offset.values_mut() {
            if !table.materialized {
                table.materialize_ranges(None, &mut sym_map.line_ranges);
            }
        }
        if !sym_map.line_ranges.is_empty() {
            sym_map
                .line_ranges
                .sort_by_key(|&(start, end, _, _)| (start, end));
        }
    }

    (info, sym_map)
}

#[derive(Default)]
struct ParsedLineTable {
    version: u16,
    files: Vec<PathBuf>,
    rows: Vec<(u64, u64, u64, u32)>,
    materialized: bool,
}

impl ParsedLineTable {
    fn file_path(&self, raw_index: u64, comp_dir: Option<&str>) -> Option<PathBuf> {
        let idx = if self.version >= 5 {
            usize::try_from(raw_index).ok()?
        } else {
            usize::try_from(raw_index.checked_sub(1)?).ok()?
        };
        let rel = self.files.get(idx)?;
        if rel.as_os_str().is_empty() {
            return None;
        }
        Some(join_comp_dir(comp_dir, rel))
    }

    fn has_valid_source_line(&self) -> bool {
        self.rows.iter().any(|&(start, end, file_idx, ln)| {
            end > start && ln > 0 && self.file_path(file_idx, None).is_some()
        })
    }

    fn materialize_ranges(
        &mut self,
        comp_dir: Option<&str>,
        out: &mut Vec<(u64, u64, PathBuf, u32)>,
    ) {
        self.materialized = true;
        for &(start, end, file_idx, ln) in &self.rows {
            if out.len() >= MAX_LINE_RANGES {
                break;
            }
            if let Some(path) = self.file_path(file_idx, comp_dir) {
                out.push((start, end, path, ln));
            }
        }
    }
}

fn join_comp_dir(comp_dir: Option<&str>, file: &Path) -> PathBuf {
    if file.is_absolute() || starts_with_drive(file) {
        return file.to_path_buf();
    }
    if let Some(dir) = comp_dir.filter(|s| !s.trim().is_empty()) {
        Path::new(dir).join(file)
    } else {
        file.to_path_buf()
    }
}

fn starts_with_drive(path: &Path) -> bool {
    let s = path.to_string_lossy();
    let b = s.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

#[derive(Clone, Copy)]
struct DwarfCursor<'a> {
    buf: &'a [u8],
    pos: usize,
    le: bool,
}

impl<'a> DwarfCursor<'a> {
    fn new(buf: &'a [u8], le: bool) -> Self {
        Self { buf, pos: 0, le }
    }

    fn is_empty(&self) -> bool {
        self.pos >= self.buf.len()
    }

    fn read_u8(&mut self) -> Option<u8> {
        let &b = self.buf.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    fn read_u16(&mut self) -> Option<u16> {
        let v = rd_int(self.buf, self.le, self.pos, 2)? as u16;
        self.pos += 2;
        Some(v)
    }

    fn read_u32(&mut self) -> Option<u32> {
        let v = rd_int(self.buf, self.le, self.pos, 4)? as u32;
        self.pos += 4;
        Some(v)
    }

    fn read_u64(&mut self) -> Option<u64> {
        let v = rd_int(self.buf, self.le, self.pos, 8)?;
        self.pos += 8;
        Some(v)
    }

    fn read_uint(&mut self, bytes: usize) -> Option<u64> {
        let v = rd_int(self.buf, self.le, self.pos, bytes)?;
        self.pos += bytes;
        Some(v)
    }

    fn read_slice(&mut self, len: usize) -> Option<&'a [u8]> {
        let s = self.buf.get(self.pos..self.pos.checked_add(len)?)?;
        self.pos += len;
        Some(s)
    }

    fn read_cstr(&mut self) -> Option<&'a [u8]> {
        let tail = self.buf.get(self.pos..)?;
        let nul = tail.iter().position(|&b| b == 0)?;
        self.pos += nul + 1;
        Some(&tail[..nul])
    }

    fn read_uleb128(&mut self) -> Option<u64> {
        let mut result = 0u64;
        let mut shift = 0u32;
        loop {
            let byte = self.read_u8()?;
            if shift >= 64 || (shift == 63 && (byte & 0x7f) > 1) {
                return None;
            }
            result |= u64::from(byte & 0x7f) << shift;
            if (byte & 0x80) == 0 {
                return Some(result);
            }
            shift += 7;
        }
    }

    fn read_sleb128(&mut self) -> Option<i64> {
        let mut result = 0i64;
        let mut shift = 0u32;
        loop {
            let byte = self.read_u8()?;
            if shift < 64 {
                result |= i64::from(byte & 0x7f) << shift;
            }
            shift += 7;
            if (byte & 0x80) == 0 {
                if shift < 64 && (byte & 0x40) != 0 {
                    result |= !0i64 << shift;
                }
                return Some(result);
            }
            if shift > 70 {
                return None;
            }
        }
    }

    fn read_initial_length(&mut self) -> Option<(usize, usize)> {
        let first = self.read_u32()?;
        if first < 0xffff_fff0 {
            Some((first as usize, 4))
        } else if first == 0xffff_ffff {
            let len = usize::try_from(self.read_u64()?).ok()?;
            Some((len, 8))
        } else {
            None
        }
    }
}

fn parse_all_debug_line_units(
    bytes: &[u8],
    le: bool,
    dwarf: &DwarfSections<'_>,
    collect_all_rows: bool,
    tables: &mut HashMap<usize, ParsedLineTable>,
) -> bool {
    let mut cur = DwarfCursor::new(bytes, le);
    let mut any_valid_source_line = false;
    let mut total_rows = 0usize;
    while !cur.is_empty() && tables.len() < MAX_DWARF_UNITS {
        let unit_offset = cur.pos;
        let Some((unit_len, offset_size)) = cur.read_initial_length() else {
            break;
        };
        if unit_len == 0 {
            continue;
        }
        let Some(unit_bytes) = cur.read_slice(unit_len) else {
            break;
        };
        let should_run_program =
            (collect_all_rows || !any_valid_source_line) && total_rows < MAX_LINE_RANGES;
        if let Some(table) = parse_single_debug_line_unit(
            unit_bytes,
            le,
            offset_size,
            dwarf,
            should_run_program,
            &mut total_rows,
        ) {
            if table.has_valid_source_line() {
                any_valid_source_line = true;
            }
            if collect_all_rows {
                tables.insert(unit_offset, table);
            } else if any_valid_source_line {
                break;
            }
        }
    }
    any_valid_source_line
}

fn parse_single_debug_line_unit(
    unit_bytes: &[u8],
    le: bool,
    offset_size: usize,
    dwarf: &DwarfSections<'_>,
    execute_program: bool,
    total_rows: &mut usize,
) -> Option<ParsedLineTable> {
    let mut cur = DwarfCursor::new(unit_bytes, le);
    let version = cur.read_u16()?;
    if !(2..=5).contains(&version) {
        return None;
    }
    let address_size = if version >= 5 {
        let addr_sz = cur.read_u8()?;
        let _seg_sel_sz = cur.read_u8()?;
        addr_sz
    } else {
        4
    };
    if !matches!(address_size, 2 | 4 | 8) {
        return None;
    }
    let header_len = usize::try_from(cur.read_uint(offset_size)?).ok()?;
    let program_start = cur.pos.checked_add(header_len)?;
    if program_start > unit_bytes.len() {
        return None;
    }

    let min_inst_len = cur.read_u8()?.max(1);
    let max_ops_per_inst = if version >= 4 {
        cur.read_u8()?.max(1)
    } else {
        1
    };
    let default_is_stmt = cur.read_u8()? != 0;
    let line_base = cur.read_u8()? as i8;
    let line_range = cur.read_u8()?;
    let opcode_base = cur.read_u8()?;
    if opcode_base == 0 {
        return None;
    }
    let std_opcode_lens = cur.read_slice((opcode_base - 1) as usize)?;

    let mut dirs: Vec<String> = Vec::new();
    let mut files: Vec<PathBuf> = Vec::new();

    if version >= 5 {
        let dir_fmt_count = cur.read_u8()? as usize;
        let mut dir_fmts = Vec::with_capacity(dir_fmt_count);
        for _ in 0..dir_fmt_count {
            dir_fmts.push((cur.read_uleb128()?, cur.read_uleb128()?));
        }
        let dir_count = usize::try_from(cur.read_uleb128()?).ok()?;
        if dir_count > MAX_LINE_TABLE_ENTRIES {
            return None;
        }
        for _ in 0..dir_count {
            let mut path_str = String::new();
            for &(content_type, form) in &dir_fmts {
                let val =
                    read_attr_value(&mut cur, form, version, offset_size, address_size, None)?;
                if content_type == 1 {
                    path_str = resolve_attr_string(&val, dwarf, None, le, offset_size)?;
                }
            }
            dirs.push(path_str);
        }

        let file_fmt_count = cur.read_u8()? as usize;
        let mut file_fmts = Vec::with_capacity(file_fmt_count);
        for _ in 0..file_fmt_count {
            file_fmts.push((cur.read_uleb128()?, cur.read_uleb128()?));
        }
        let file_count = usize::try_from(cur.read_uleb128()?).ok()?;
        if file_count > MAX_LINE_TABLE_ENTRIES {
            return None;
        }
        for _ in 0..file_count {
            let mut file_name = String::new();
            let mut dir_idx: Option<usize> = None;
            for &(content_type, form) in &file_fmts {
                let val =
                    read_attr_value(&mut cur, form, version, offset_size, address_size, None)?;
                match content_type {
                    1 => {
                        file_name = resolve_attr_string(&val, dwarf, None, le, offset_size)?;
                    }
                    2 => {
                        dir_idx = val.as_u64().and_then(|v| usize::try_from(v).ok());
                    }
                    _ => {}
                }
            }
            files.push(combine_line_dir_and_file_v5(&dirs, dir_idx, &file_name));
        }
    } else {
        loop {
            let entry = cur.read_cstr()?;
            if entry.is_empty() {
                break;
            }
            if dirs.len() >= MAX_LINE_TABLE_ENTRIES {
                return None;
            }
            dirs.push(decode_dwarf_bytes(entry));
        }
        loop {
            let name_bytes = cur.read_cstr()?;
            if name_bytes.is_empty() {
                break;
            }
            if files.len() >= MAX_LINE_TABLE_ENTRIES {
                return None;
            }
            let dir_idx = usize::try_from(cur.read_uleb128()?).ok()?;
            let _mtime = cur.read_uleb128()?;
            let _size = cur.read_uleb128()?;
            let name = decode_dwarf_bytes(name_bytes);
            files.push(combine_line_dir_and_file_v4(&dirs, dir_idx, &name));
        }
    }

    let mut table = ParsedLineTable {
        version,
        files,
        rows: Vec::new(),
        materialized: false,
    };

    if execute_program && line_range > 0 && program_start < unit_bytes.len() {
        run_line_program(
            &unit_bytes[program_start..],
            le,
            min_inst_len,
            max_ops_per_inst,
            default_is_stmt,
            line_base,
            line_range,
            opcode_base,
            std_opcode_lens,
            &dirs,
            &mut table,
            total_rows,
        );
    }

    Some(table)
}

fn combine_line_dir_and_file_v4(dirs: &[String], dir_idx_1based: usize, name: &str) -> PathBuf {
    let p = Path::new(name);
    if p.is_absolute() || starts_with_drive(p) || dir_idx_1based == 0 {
        return p.to_path_buf();
    }
    if let Some(dir) = dirs.get(dir_idx_1based - 1).filter(|d| !d.is_empty()) {
        Path::new(dir).join(p)
    } else {
        p.to_path_buf()
    }
}

fn combine_line_dir_and_file_v5(
    dirs: &[String],
    dir_idx_0based: Option<usize>,
    name: &str,
) -> PathBuf {
    let p = Path::new(name);
    if p.is_absolute() || starts_with_drive(p) {
        return p.to_path_buf();
    }
    if let Some(dir) = dir_idx_0based
        .and_then(|i| dirs.get(i))
        .filter(|d| !d.is_empty())
    {
        Path::new(dir).join(p)
    } else {
        p.to_path_buf()
    }
}

#[allow(clippy::too_many_arguments)]
fn run_line_program(
    program: &[u8],
    le: bool,
    min_inst_len: u8,
    max_ops_per_inst: u8,
    default_is_stmt: bool,
    line_base: i8,
    line_range: u8,
    opcode_base: u8,
    std_opcode_lens: &[u8],
    dirs: &[String],
    table: &mut ParsedLineTable,
    total_rows: &mut usize,
) {
    let mut cur = DwarfCursor::new(program, le);
    let mut address = 0u64;
    let mut op_index = 0u64;
    let mut file = 1u64;
    let mut line = 1i64;
    let mut _is_stmt = default_is_stmt;
    let mut seq_rows: Vec<(u64, u64, u32)> = Vec::new();
    let mut ops_executed = 0usize;

    let advance_addr = |addr: &mut u64, op_idx: &mut u64, op_advance: u64| {
        let max_ops = u64::from(max_ops_per_inst);
        let total_ops = op_idx.saturating_add(op_advance);
        *addr = addr.saturating_add((total_ops / max_ops).saturating_mul(u64::from(min_inst_len)));
        *op_idx = total_ops % max_ops;
    };

    let flush_sequence = |rows: &mut Vec<(u64, u64, u32)>,
                          end_addr: u64,
                          out: &mut Vec<(u64, u64, u64, u32)>,
                          total: &mut usize| {
        for i in 0..rows.len() {
            if *total >= MAX_LINE_RANGES {
                break;
            }
            let (start, file_idx, ln) = rows[i];
            let next = rows.get(i + 1).map_or(end_addr, |&(a, _, _)| a);
            if next > start && ln > 0 {
                out.push((start, next, file_idx, ln));
                *total += 1;
            }
        }
        rows.clear();
    };

    while !cur.is_empty() && ops_executed < MAX_LINE_PROGRAM_OPS && *total_rows < MAX_LINE_RANGES {
        ops_executed += 1;
        let Some(op) = cur.read_u8() else { break };
        if op == 0 {
            let Some(ext_len) = cur.read_uleb128().and_then(|v| usize::try_from(v).ok()) else {
                break;
            };
            let Some(ext_bytes) = cur.read_slice(ext_len) else {
                break;
            };
            let mut ext = DwarfCursor::new(ext_bytes, le);
            let Some(sub_op) = ext.read_u8() else {
                continue;
            };
            match sub_op {
                1 => {
                    // DW_LNE_end_sequence
                    flush_sequence(&mut seq_rows, address, &mut table.rows, total_rows);
                    address = 0;
                    op_index = 0;
                    file = 1;
                    line = 1;
                    _is_stmt = default_is_stmt;
                }
                2 => {
                    // DW_LNE_set_address
                    let rem = ext_bytes.len().saturating_sub(1);
                    if matches!(rem, 2 | 4 | 8)
                        && let Some(a) = ext.read_uint(rem)
                    {
                        address = a;
                        op_index = 0;
                    }
                }
                3 => {
                    // DW_LNE_define_file (v2-v4)
                    if table.files.len() < MAX_LINE_TABLE_ENTRIES
                        && let Some(name_b) = ext.read_cstr()
                        && let Some(dir_idx) =
                            ext.read_uleb128().and_then(|v| usize::try_from(v).ok())
                    {
                        let _ = ext.read_uleb128();
                        let _ = ext.read_uleb128();
                        let name = decode_dwarf_bytes(name_bytes_nonempty(name_b));
                        table
                            .files
                            .push(combine_line_dir_and_file_v4(dirs, dir_idx, &name));
                    }
                }
                _ => {}
            }
        } else if op < opcode_base {
            match op {
                1 => {
                    // DW_LNS_copy
                    if line > 0 && seq_rows.len() < MAX_LINE_RANGES {
                        seq_rows.push((address, file, line as u32));
                    }
                }
                2 => {
                    let Some(adv) = cur.read_uleb128() else { break };
                    advance_addr(&mut address, &mut op_index, adv);
                }
                3 => {
                    let Some(delta) = cur.read_sleb128() else {
                        break;
                    };
                    line = line.saturating_add(delta);
                }
                4 => {
                    let Some(f) = cur.read_uleb128() else { break };
                    file = f;
                }
                5 => {
                    if cur.read_uleb128().is_none() {
                        break;
                    }
                }
                6 => {
                    _is_stmt = !_is_stmt;
                }
                7 => {}
                8 => {
                    let adj = 255 - opcode_base;
                    advance_addr(&mut address, &mut op_index, u64::from(adj / line_range));
                }
                9 => {
                    let Some(fixed) = cur.read_u16() else { break };
                    address = address.saturating_add(u64::from(fixed));
                    op_index = 0;
                }
                _ => {
                    let arg_cnt = std_opcode_lens.get((op - 1) as usize).copied().unwrap_or(0);
                    let mut ok = true;
                    for _ in 0..arg_cnt {
                        if cur.read_uleb128().is_none() {
                            ok = false;
                            break;
                        }
                    }
                    if !ok {
                        break;
                    }
                }
            }
        } else {
            let adjusted = op - opcode_base;
            let op_advance = u64::from(adjusted / line_range);
            let line_inc = i64::from(line_base) + i64::from(adjusted % line_range);
            advance_addr(&mut address, &mut op_index, op_advance);
            line = line.saturating_add(line_inc);
            if line > 0 && seq_rows.len() < MAX_LINE_RANGES {
                seq_rows.push((address, file, line as u32));
            }
        }
    }
}

fn name_bytes_nonempty(b: &[u8]) -> &[u8] {
    b
}

#[derive(Clone, Debug)]
struct AbbrevEntry {
    tag: u64,
    has_children: bool,
    attrs: Vec<(u64, u64, Option<i64>)>,
}

#[derive(Clone, Debug)]
enum AttrValue<'a> {
    Uint(u64),
    Sint(i64),
    Flag,
    Bytes(&'a [u8]),
    StrOffset(usize),
    LineStrOffset(usize),
    StrIndex(usize),
    AddrIndex(usize),
}

impl AttrValue<'_> {
    fn as_u64(&self) -> Option<u64> {
        match *self {
            Self::Uint(v) => Some(v),
            Self::Sint(v) => u64::try_from(v).ok(),
            Self::StrOffset(v)
            | Self::LineStrOffset(v)
            | Self::StrIndex(v)
            | Self::AddrIndex(v) => Some(v as u64),
            _ => None,
        }
    }
}

fn parse_abbrev_table(abbrev_bytes: &[u8], offset: usize) -> Option<HashMap<u64, AbbrevEntry>> {
    let slice = abbrev_bytes.get(offset..)?;
    let mut cur = DwarfCursor::new(slice, true);
    let mut map = HashMap::new();
    while !cur.is_empty() {
        let code = cur.read_uleb128()?;
        if code == 0 {
            break;
        }
        if map.len() >= MAX_ABBREV_ENTRIES_PER_TABLE {
            return None;
        }
        let tag = cur.read_uleb128()?;
        let has_children = cur.read_u8()? != 0;
        let mut attrs = Vec::new();
        loop {
            let name = cur.read_uleb128()?;
            let form = cur.read_uleb128()?;
            if name == 0 && form == 0 {
                break;
            }
            if attrs.len() >= MAX_ABBREV_ATTRS_PER_ENTRY {
                return None;
            }
            let implicit = if form == 0x21 {
                Some(cur.read_sleb128()?)
            } else {
                None
            };
            attrs.push((name, form, implicit));
        }
        map.insert(
            code,
            AbbrevEntry {
                tag,
                has_children,
                attrs,
            },
        );
    }
    Some(map)
}

fn read_attr_value<'a>(
    cur: &mut DwarfCursor<'a>,
    mut form: u64,
    version: u16,
    offset_size: usize,
    address_size: u8,
    implicit_const: Option<i64>,
) -> Option<AttrValue<'a>> {
    let mut indirect_hops = 0usize;
    while form == 0x16 {
        // DW_FORM_indirect
        if indirect_hops >= MAX_INDIRECT_FORMS {
            return None;
        }
        indirect_hops += 1;
        form = cur.read_uleb128()?;
    }
    match form {
        0x01 => Some(AttrValue::Uint(cur.read_uint(address_size as usize)?)), // DW_FORM_addr
        0x03 => {
            let n = cur.read_u16()? as usize;
            Some(AttrValue::Bytes(cur.read_slice(n)?))
        }
        0x04 => {
            let n = cur.read_u32()? as usize;
            Some(AttrValue::Bytes(cur.read_slice(n)?))
        }
        0x05 | 0x12 => Some(AttrValue::Uint(u64::from(cur.read_u16()?))),
        0x06 | 0x13 | 0x1c => Some(AttrValue::Uint(u64::from(cur.read_u32()?))),
        0x07 | 0x14 | 0x20 | 0x24 => Some(AttrValue::Uint(cur.read_u64()?)),
        0x08 => Some(AttrValue::Bytes(cur.read_cstr()?)), // DW_FORM_string
        0x09 | 0x18 => {
            let n = usize::try_from(cur.read_uleb128()?).ok()?;
            Some(AttrValue::Bytes(cur.read_slice(n)?))
        }
        0x0a => {
            let n = cur.read_u8()? as usize;
            Some(AttrValue::Bytes(cur.read_slice(n)?))
        }
        0x0b | 0x11 => Some(AttrValue::Uint(u64::from(cur.read_u8()?))),
        0x0c => {
            let _ = cur.read_u8()?;
            Some(AttrValue::Flag)
        }
        0x0d => Some(AttrValue::Sint(cur.read_sleb128()?)),
        0x0e => Some(AttrValue::StrOffset(
            usize::try_from(cur.read_uint(offset_size)?).ok()?,
        )),
        0x0f | 0x15 | 0x22 | 0x23 => Some(AttrValue::Uint(cur.read_uleb128()?)),
        0x10 => {
            // DW_FORM_ref_addr: address_size in DWARF v2, offset_size in DWARF v3+
            let sz = if version == 2 {
                address_size as usize
            } else {
                offset_size
            };
            Some(AttrValue::Uint(cur.read_uint(sz)?))
        }
        0x17 | 0x1d => Some(AttrValue::Uint(cur.read_uint(offset_size)?)), // DW_FORM_sec_offset
        0x19 => Some(AttrValue::Flag),                                     // DW_FORM_flag_present
        0x1a => Some(AttrValue::StrIndex(
            usize::try_from(cur.read_uleb128()?).ok()?,
        )),
        0x1b => Some(AttrValue::AddrIndex(
            usize::try_from(cur.read_uleb128()?).ok()?,
        )),
        0x1e => Some(AttrValue::Bytes(cur.read_slice(16)?)), // DW_FORM_data16
        0x1f => Some(AttrValue::LineStrOffset(
            usize::try_from(cur.read_uint(offset_size)?).ok()?,
        )),
        0x21 => Some(AttrValue::Sint(implicit_const?)), // DW_FORM_implicit_const
        0x25 => Some(AttrValue::StrIndex(cur.read_u8()? as usize)),
        0x26 => Some(AttrValue::StrIndex(cur.read_u16()? as usize)),
        0x27 => Some(AttrValue::StrIndex(cur.read_uint(3)? as usize)),
        0x28 => Some(AttrValue::StrIndex(cur.read_u32()? as usize)),
        0x29 => Some(AttrValue::AddrIndex(cur.read_u8()? as usize)),
        0x2a => Some(AttrValue::AddrIndex(cur.read_u16()? as usize)),
        0x2b => Some(AttrValue::AddrIndex(cur.read_uint(3)? as usize)),
        0x2c => Some(AttrValue::AddrIndex(cur.read_u32()? as usize)),
        _ => None,
    }
}

fn resolve_attr_string(
    val: &AttrValue<'_>,
    dwarf: &DwarfSections<'_>,
    str_offsets_base: Option<usize>,
    le: bool,
    offset_size: usize,
) -> Option<String> {
    match *val {
        AttrValue::Bytes(b) => Some(decode_dwarf_bytes(b)),
        AttrValue::StrOffset(off) => {
            let s = cstr_at(dwarf.debug_str.as_deref()?, off)?;
            Some(decode_dwarf_bytes(s))
        }
        AttrValue::LineStrOffset(off) => {
            let s = cstr_at(dwarf.debug_line_str.as_deref()?, off)?;
            Some(decode_dwarf_bytes(s))
        }
        AttrValue::StrIndex(idx) => {
            let table = dwarf.debug_str_offsets.as_deref()?;
            // If `DW_AT_str_offsets_base` wasn't parsed yet (e.g. inside `.debug_line` v5 before CU),
            // DWARF v5 `.debug_str_offsets` header is 8 bytes (32-bit) or 16 bytes (64-bit).
            let base = str_offsets_base.unwrap_or(if offset_size == 8 { 16 } else { 8 });
            let entry_off = base.checked_add(idx.checked_mul(offset_size)?)?;
            let str_off = usize::try_from(rd_int(table, le, entry_off, offset_size)?).ok()?;
            let s = cstr_at(dwarf.debug_str.as_deref()?, str_off)?;
            Some(decode_dwarf_bytes(s))
        }
        _ => None,
    }
}

fn resolve_attr_address(
    val: &AttrValue<'_>,
    dwarf: &DwarfSections<'_>,
    addr_base: Option<usize>,
    le: bool,
    address_size: u8,
) -> Option<u64> {
    match *val {
        AttrValue::Uint(v) => Some(v),
        AttrValue::AddrIndex(idx) => {
            let table = dwarf.debug_addr.as_deref()?;
            let base = addr_base.unwrap_or(8);
            let step = address_size as usize;
            let off = base.checked_add(idx.checked_mul(step)?)?;
            rd_int(table, le, off, step)
        }
        _ => None,
    }
}

fn decode_location_expr_address(
    expr: &[u8],
    le: bool,
    address_size: u8,
    dwarf: &DwarfSections<'_>,
    addr_base: Option<usize>,
) -> Option<u64> {
    let mut cur = DwarfCursor::new(expr, le);
    let op = cur.read_u8()?;
    let base = match op {
        0x03 => cur.read_uint(address_size as usize)?, // DW_OP_addr
        0xa1 => {
            // DW_OP_addrx
            let idx = usize::try_from(cur.read_uleb128()?).ok()?;
            resolve_attr_address(
                &AttrValue::AddrIndex(idx),
                dwarf,
                addr_base,
                le,
                address_size,
            )?
        }
        _ => return None,
    };
    if cur.is_empty() {
        return Some(base);
    }
    // Support merged-global constant offsets (`DW_OP_plus_uconst` or `DW_OP_lit0..31` + `DW_OP_plus`).
    match cur.read_u8()? {
        0x23 => {
            let addend = cur.read_uleb128()?;
            cur.is_empty().then(|| base.wrapping_add(addend))
        }
        lit @ 0x30..=0x4f => {
            let addend = u64::from(lit - 0x30);
            (cur.read_u8() == Some(0x22) && cur.is_empty()).then(|| base.wrapping_add(addend))
        }
        _ => None,
    }
}

fn parse_debug_info_units(
    info_bytes: &[u8],
    le: bool,
    dwarf: &DwarfSections<'_>,
    line_tables: &mut HashMap<usize, ParsedLineTable>,
    collect_symbols: bool,
    debug_info: &mut ElfDebugInfo,
    sym_map: &mut DwarfSymbolMap,
) -> bool {
    let mut cur = DwarfCursor::new(info_bytes, le);
    let mut header_unit_count = 0usize;
    let mut parseable_cu_count = 0usize;
    let mut total_dies = 0usize;
    let mut abbrev_cache: HashMap<usize, Option<Rc<HashMap<u64, AbbrevEntry>>>> = HashMap::new();

    while !cur.is_empty() && header_unit_count < MAX_DWARF_UNITS {
        let Some((unit_len, offset_size)) = cur.read_initial_length() else {
            break;
        };
        if unit_len == 0 {
            continue;
        }
        let Some(unit_bytes) = cur.read_slice(unit_len) else {
            break;
        };
        let mut ucur = DwarfCursor::new(unit_bytes, le);
        let Some(version) = ucur.read_u16() else {
            continue;
        };
        if !(2..=5).contains(&version) {
            continue;
        }

        let (unit_type, abbrev_offset, address_size) = if version >= 5 {
            let Some(ut) = ucur.read_u8() else { continue };
            let Some(addr_sz) = ucur.read_u8() else {
                continue;
            };
            let Some(abbr) = ucur
                .read_uint(offset_size)
                .and_then(|v| usize::try_from(v).ok())
            else {
                continue;
            };
            match ut {
                0x04 | 0x05 => {
                    // DW_UT_skeleton | DW_UT_split_compile
                    debug_info.split_debug_reference = true;
                    if ucur.read_u64().is_none() {
                        continue;
                    }
                }
                0x02 | 0x06 => {
                    // DW_UT_type | DW_UT_split_type
                    if ut == 0x06 {
                        debug_info.split_debug_reference = true;
                    }
                    if ucur.read_u64().is_none() || ucur.read_uint(offset_size).is_none() {
                        continue;
                    }
                }
                0x01 | 0x03 => {}
                _ => continue,
            }
            (ut, abbr, addr_sz)
        } else {
            let Some(abbr) = ucur
                .read_uint(offset_size)
                .and_then(|v| usize::try_from(v).ok())
            else {
                continue;
            };
            let Some(addr_sz) = ucur.read_u8() else {
                continue;
            };
            (0x01, abbr, addr_sz)
        };

        if !matches!(address_size, 2 | 4 | 8) {
            continue;
        }
        header_unit_count += 1;
        let v_u8 = version as u8;
        if !debug_info.dwarf_versions.contains(&v_u8) {
            debug_info.dwarf_versions.push(v_u8);
        }

        let Some(abbrev_sec) = dwarf.debug_abbrev.as_deref() else {
            continue;
        };
        let abbrevs = abbrev_cache
            .entry(abbrev_offset)
            .or_insert_with(|| parse_abbrev_table(abbrev_sec, abbrev_offset).map(Rc::new))
            .clone();
        let Some(abbrevs) = abbrevs else {
            continue;
        };

        let mut cu_name: Option<String> = None;
        let mut comp_dir: Option<String> = None;
        let mut cu_source_file: Option<PathBuf> = None;
        let mut stmt_list: Option<usize> = None;
        let mut str_offsets_base: Option<usize> = None;
        let mut addr_base: Option<usize> = None;
        let mut is_first_die = true;
        let mut depth = 0usize;

        while !ucur.is_empty() && total_dies < MAX_DWARF_DIES_TOTAL {
            let Some(code) = ucur.read_uleb128() else {
                break;
            };
            if code == 0 {
                if is_first_die {
                    break;
                }
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    // End of root CU DIE (ignores trailing 4-byte alignment zero-padding emitted by Keil armcc).
                    break;
                }
                continue;
            }
            total_dies += 1;
            let Some(entry) = abbrevs.get(&code) else {
                break;
            };
            let die_depth = depth;

            let mut die_name: Option<String> = None;
            let mut die_linkage_name: Option<String> = None;
            let mut die_decl_file: Option<u64> = None;
            let mut die_decl_line: Option<u32> = None;
            let mut die_addr: Option<u64> = None;
            let mut die_is_declaration = false;
            let mut raw_cu_name_attr: Option<AttrValue<'_>> = None;
            let mut raw_comp_dir_attr: Option<AttrValue<'_>> = None;
            let mut attr_decode_failed = false;

            for &(attr_name, form, implicit) in &entry.attrs {
                let Some(val) = read_attr_value(
                    &mut ucur,
                    form,
                    version,
                    offset_size,
                    address_size,
                    implicit,
                ) else {
                    attr_decode_failed = true;
                    ucur.pos = unit_bytes.len();
                    break;
                };

                // DW_AT_dwo_name (0x76) or DW_AT_GNU_dwo_name (0x2130)
                if matches!(attr_name, 0x76 | 0x2130) {
                    debug_info.split_debug_reference = true;
                }

                if is_first_die {
                    match attr_name {
                        0x03 => raw_cu_name_attr = Some(val), // DW_AT_name
                        0x10 => stmt_list = val.as_u64().and_then(|v| usize::try_from(v).ok()), // DW_AT_stmt_list
                        0x1b => raw_comp_dir_attr = Some(val), // DW_AT_comp_dir
                        0x72 => {
                            str_offsets_base = val.as_u64().and_then(|v| usize::try_from(v).ok())
                        }
                        0x73 => addr_base = val.as_u64().and_then(|v| usize::try_from(v).ok()),
                        _ => {}
                    }
                } else if collect_symbols && matches!(entry.tag, 0x2e | 0x34) {
                    // DW_TAG_subprogram (0x2e) | DW_TAG_variable (0x34)
                    match attr_name {
                        0x03 => {
                            die_name =
                                resolve_attr_string(&val, dwarf, str_offsets_base, le, offset_size)
                        }
                        0x6e | 0x2007 => {
                            die_linkage_name =
                                resolve_attr_string(&val, dwarf, str_offsets_base, le, offset_size)
                        }
                        0x3a => die_decl_file = val.as_u64(),
                        0x3b => {
                            die_decl_line = val
                                .as_u64()
                                .and_then(|v| u32::try_from(v).ok())
                                .filter(|&l| l > 0)
                        }
                        0x3c => {
                            // DW_AT_declaration
                            die_is_declaration =
                                matches!(val, AttrValue::Flag) || val.as_u64().unwrap_or(0) != 0;
                        }
                        0x11 => {
                            // DW_AT_low_pc
                            die_addr =
                                resolve_attr_address(&val, dwarf, addr_base, le, address_size)
                                    .map(|a| a & !1)
                        }
                        0x02 => {
                            // DW_AT_location
                            if let AttrValue::Bytes(expr) = val {
                                die_addr = decode_location_expr_address(
                                    expr,
                                    le,
                                    address_size,
                                    dwarf,
                                    addr_base,
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }

            if attr_decode_failed {
                break;
            }

            if entry.has_children {
                if depth >= MAX_DWARF_DIE_DEPTH {
                    break;
                }
                depth += 1;
            }

            if is_first_die {
                let mut string_ref_broken = false;
                if let Some(attr) = raw_cu_name_attr {
                    match resolve_attr_string(&attr, dwarf, str_offsets_base, le, offset_size) {
                        Some(s) => cu_name = Some(s),
                        None => string_ref_broken = true,
                    }
                }
                if let Some(attr) = raw_comp_dir_attr {
                    match resolve_attr_string(&attr, dwarf, str_offsets_base, le, offset_size) {
                        Some(s) => comp_dir = Some(s),
                        None => string_ref_broken = true,
                    }
                }
                if string_ref_broken {
                    break;
                }
                // Count as an eligible compile/partial unit only once its abbrev entry and root CU DIE decoded cleanly.
                if matches!(unit_type, 0x01 | 0x03 | 0x04 | 0x05)
                    && matches!(entry.tag, 0x11 | 0x3c)
                {
                    parseable_cu_count += 1;
                }
                if let Some(name) = cu_name.as_deref().filter(|s| !s.trim().is_empty()) {
                    cu_source_file = Some(join_comp_dir(comp_dir.as_deref(), Path::new(name)));
                }
                if collect_symbols
                    && let Some(stmt_off) = stmt_list
                    && let Some(lt) = line_tables.get_mut(&stmt_off)
                    && !lt.materialized
                {
                    lt.materialize_ranges(comp_dir.as_deref(), &mut sym_map.line_ranges);
                }
                is_first_die = false;
                if !entry.has_children || (!collect_symbols && unit_type == 0x01) {
                    break;
                }
                continue;
            }

            // Never index non-static local/register variables (`DW_TAG_variable` nested inside functions
            // without a static memory address) or pure `extern` forward `DW_AT_declaration` DIEs.
            let eligible_die = match entry.tag {
                0x2e => !die_is_declaration,
                0x34 => !die_is_declaration && (die_addr.is_some() || die_depth == 1),
                _ => false,
            };

            if collect_symbols && eligible_die {
                let resolved_loc: Option<(PathBuf, Option<u32>)> =
                    if let (Some(file_idx), Some(stmt_off)) = (die_decl_file, stmt_list)
                        && let Some(lt) = line_tables.get(&stmt_off)
                        && let Some(path) = lt.file_path(file_idx, comp_dir.as_deref())
                    {
                        Some((path, die_decl_line))
                    } else {
                        // Keil AC5 (`armcc 5.06`) places global variables in dedicated CUs with `DW_AT_name` +
                        // `DW_AT_comp_dir` and `DW_OP_addr`, omitting `DW_AT_stmt_list` and `DW_AT_decl_line`.
                        cu_source_file.as_ref().map(|p| (p.clone(), die_decl_line))
                    };

                if let Some((path, line_opt)) = resolved_loc {
                    if let Some(addr) = die_addr.filter(|&a| a != 0) {
                        sym_map.record_addr(addr, path.clone(), line_opt);
                    }
                    if let Some(link) = die_linkage_name.filter(|s| !s.is_empty()) {
                        sym_map.record_name(link, path.clone(), line_opt);
                    }
                    if let Some(nm) = die_name.filter(|s| !s.is_empty()) {
                        sym_map.record_name(nm, path, line_opt);
                    }
                }
            }
        }
    }

    debug_info.dwarf_versions.sort_unstable();
    debug_info.dwarf_versions.dedup();
    parseable_cu_count > 0
}

// ============================================================================
// Static LMA/VMA Section & Symbol Memory Analyzer (`A2-01`)
// ============================================================================

#[derive(Clone, Debug)]
struct RegionBucket {
    name: String,
    kind: MemoryRegionKind,
    origin: u64,
    capacity_bytes: Option<u64>,
    intervals: Vec<(u128, u128)>,
    declared: bool,
}

/// Merges half-open `[start, end)` intervals, returning `(union_bytes, had_strict_overlap, min_start, max_end)`.
fn merge_and_sum_intervals(intervals: &[(u128, u128)]) -> (u64, bool, Option<u128>, Option<u128>) {
    let mut valid: Vec<(u128, u128)> = intervals.iter().copied().filter(|&(s, e)| s < e).collect();
    if valid.is_empty() {
        return (0, false, None, None);
    }
    valid.sort_unstable_by_key(|&(s, e)| (s, e));
    let min_start = valid.first().map(|&(s, _)| s);
    let mut max_end = valid[0].1;
    let mut cur_start = valid[0].0;
    let mut cur_end = valid[0].1;
    let mut total: u128 = 0;
    let mut had_overlap = false;

    for &(s, e) in &valid[1..] {
        if e > max_end {
            max_end = e;
        }
        if s < cur_end {
            had_overlap = true;
            if e > cur_end {
                cur_end = e;
            }
        } else if s == cur_end {
            cur_end = e;
        } else {
            total = total.saturating_add(cur_end - cur_start);
            cur_start = s;
            cur_end = e;
        }
    }
    total = total.saturating_add(cur_end - cur_start);
    let clamped = u64::try_from(total).unwrap_or(u64::MAX);
    (clamped, had_overlap, min_start, Some(max_end))
}

#[derive(Default)]
struct IntervalPlacementResult {
    /// `(bucket_index, sub_start, sub_end)` slices placed into declared or inferred buckets.
    placed: Vec<(usize, u128, u128)>,
    has_unmapped: bool,
}

/// Analyzes an ELF32/64 binary's static Flash (`PT_LOAD` LMA) and RAM (`SHF_ALLOC` VMA) footprint,
/// half-open region bound checks, address overlap deduplication, Top symbols with source locations,
/// and optional `armlink` summary.
///
/// Returns `None` if `bytes` is not a readable ELF with valid section headers.
pub fn analyze_elf_memory_usage(
    bytes: &[u8],
    options: &ElfAnalyzeOptions,
) -> Option<FirmwareMemoryUsage> {
    let elf = ElfView::parse(bytes)?;
    let phdrs = elf.program_headers()?;
    let shdrs = elf.section_headers()?;

    let (_, dwarf_symbols) = inspect_dwarf_internal(bytes, options.top_symbols_limit > 0);

    let load_segments: Vec<&RawPhdr> = phdrs.iter().filter(|p| p.p_type == PT_LOAD).collect();
    let load_segment_count = load_segments.iter().filter(|p| p.p_memsz > 0).count() as u32;

    let mut buckets: Vec<RegionBucket> = options
        .layout
        .regions
        .iter()
        .map(|r| RegionBucket {
            name: r.name.clone(),
            kind: r.kind,
            origin: r.origin,
            capacity_bytes: r.capacity_bytes,
            intervals: Vec::new(),
            declared: true,
        })
        .collect();

    let mut sections_out: Vec<ElfSectionUsage> = Vec::new();
    let mut section_residency_by_index: HashMap<usize, SectionResidencyKind> = HashMap::new();
    let mut section_name_by_index: HashMap<usize, String> = HashMap::new();

    let mut stack_heap_intervals: Vec<(u128, u128)> = Vec::new();
    let mut has_external_flash_regions = false;
    let mut has_unmapped_regions = false;
    let mut has_unmapped_lma = false;
    let mut has_unmapped_vma = false;

    // 1. Authoritative Flash / physical load accounting directly from all `PT_LOAD` segments (`p_filesz > 0`).
    if !load_segments.is_empty() {
        for seg in &load_segments {
            if seg.p_filesz == 0 {
                continue;
            }
            let start = u128::from(seg.p_paddr);
            let end = start + u128::from(seg.p_filesz);
            let is_seg_writable = (seg.p_flags & 0x2) != 0;
            let placement = place_half_open_interval(
                &mut buckets,
                start,
                end,
                is_seg_writable,
                true,
                elf.machine,
            );
            if placement.has_unmapped {
                has_unmapped_regions = true;
                has_unmapped_lma = true;
            }
            for (idx, sub_s, sub_e) in placement.placed {
                match buckets[idx].kind {
                    MemoryRegionKind::Flash => {
                        buckets[idx].intervals.push((sub_s, sub_e));
                    }
                    MemoryRegionKind::ExternalFlash => {
                        buckets[idx].intervals.push((sub_s, sub_e));
                        has_external_flash_regions = true;
                    }
                    MemoryRegionKind::Ram
                    | MemoryRegionKind::Sram
                    | MemoryRegionKind::CcmRam
                    | MemoryRegionKind::ExternalRam => {
                        // RAM-loaded segment (e.g. SRAM-only debug stub): RAM residency is accounted via `SHF_ALLOC` VMA below.
                    }
                }
            }
        }
    }

    // 2. Resident `SHF_ALLOC` section VMA RAM accounting + per-section Flash/RAM attribution across all matching `PT_LOAD`s.
    for (sec_idx, sh) in shdrs.iter().enumerate() {
        if (sh.sh_flags & SHF_ALLOC) == 0 || sh.sh_size == 0 || is_non_resident_section(&sh.name) {
            continue;
        }
        let sec_name = String::from_utf8_lossy(&sh.name).into_owned();
        let is_nobits = sh.sh_type == SHT_NOBITS;
        let is_writable = (sh.sh_flags & SHF_WRITE) != 0;
        let is_stack_or_heap = is_static_stack_or_heap_section(&sec_name);

        let (primary_lma, sec_lma_intervals) = resolve_section_lma_intervals(sh, &load_segments);

        let mut sec_flash_intervals: Vec<(u128, u128)> = Vec::new();
        let mut sec_ram_intervals: Vec<(u128, u128)> = Vec::new();
        let mut flash_region_name = None;
        let mut ram_region_name = None;
        let mut touched_ext_flash = false;

        for (lma_s, lma_e) in sec_lma_intervals {
            let placement = place_half_open_interval(
                &mut buckets,
                lma_s,
                lma_e,
                is_writable || is_nobits,
                true,
                elf.machine,
            );
            if load_segments.is_empty() && placement.has_unmapped {
                has_unmapped_regions = true;
                has_unmapped_lma = true;
            }
            for (idx, sub_s, sub_e) in placement.placed {
                match buckets[idx].kind {
                    MemoryRegionKind::Flash => {
                        if load_segments.is_empty() {
                            buckets[idx].intervals.push((sub_s, sub_e));
                        }
                        sec_flash_intervals.push((sub_s, sub_e));
                        if flash_region_name.is_none() {
                            flash_region_name = Some(buckets[idx].name.clone());
                        }
                    }
                    MemoryRegionKind::ExternalFlash => {
                        if load_segments.is_empty() {
                            buckets[idx].intervals.push((sub_s, sub_e));
                        }
                        has_external_flash_regions = true;
                        touched_ext_flash = true;
                        if flash_region_name.is_none() {
                            flash_region_name = Some(buckets[idx].name.clone());
                        }
                    }
                    MemoryRegionKind::Ram
                    | MemoryRegionKind::Sram
                    | MemoryRegionKind::CcmRam
                    | MemoryRegionKind::ExternalRam => {}
                }
            }
        }
        let (sec_flash_bytes, _, _, _) = merge_and_sum_intervals(&sec_flash_intervals);

        let vma_start = u128::from(sh.sh_addr);
        let vma_end = vma_start + u128::from(sh.sh_size);
        let vma_placement = place_half_open_interval(
            &mut buckets,
            vma_start,
            vma_end,
            is_writable || is_nobits,
            false,
            elf.machine,
        );
        if vma_placement.has_unmapped && (is_nobits || (sec_flash_bytes == 0 && !touched_ext_flash))
        {
            has_unmapped_regions = true;
            has_unmapped_vma = true;
        }
        for (idx, sub_s, sub_e) in vma_placement.placed {
            match buckets[idx].kind {
                MemoryRegionKind::Ram | MemoryRegionKind::Sram | MemoryRegionKind::CcmRam => {
                    buckets[idx].intervals.push((sub_s, sub_e));
                    sec_ram_intervals.push((sub_s, sub_e));
                    if ram_region_name.is_none() {
                        ram_region_name = Some(buckets[idx].name.clone());
                    }
                    if is_stack_or_heap {
                        stack_heap_intervals.push((sub_s, sub_e));
                    }
                }
                MemoryRegionKind::ExternalRam => {
                    buckets[idx].intervals.push((sub_s, sub_e));
                    sec_ram_intervals.push((sub_s, sub_e));
                    if ram_region_name.is_none() {
                        ram_region_name = Some(buckets[idx].name.clone());
                    }
                }
                MemoryRegionKind::Flash | MemoryRegionKind::ExternalFlash => {}
            }
        }
        let (sec_ram_bytes, _, _, _) = merge_and_sum_intervals(&sec_ram_intervals);

        let residency = if sec_flash_bytes > 0 && sec_ram_bytes > 0 {
            SectionResidencyKind::FlashAndRam
        } else if sec_flash_bytes > 0 {
            SectionResidencyKind::FlashOnly
        } else if sec_ram_bytes > 0 {
            SectionResidencyKind::RamOnly
        } else if touched_ext_flash {
            SectionResidencyKind::ExternalFlash
        } else {
            SectionResidencyKind::Other
        };

        section_residency_by_index.insert(sec_idx, residency);
        section_name_by_index.insert(sec_idx, sec_name.clone());

        sections_out.push(ElfSectionUsage {
            name: sec_name,
            vma: sh.sh_addr,
            lma: primary_lma,
            size_bytes: sh.sh_size,
            flash_bytes: sec_flash_bytes,
            ram_bytes: sec_ram_bytes,
            residency,
            flash_region: flash_region_name,
            ram_region: ram_region_name,
            is_static_stack_or_heap: is_stack_or_heap,
        });
    }

    let mut all_internal_flash_intervals: Vec<(u128, u128)> = Vec::new();
    let mut all_internal_ram_intervals: Vec<(u128, u128)> = Vec::new();
    let mut has_flash_lma_overlap = false;
    let mut has_ram_vma_overlap = false;
    let mut has_undeclared_internal_flash = false;
    let mut has_undeclared_internal_ram = false;

    let mut regions: Vec<RegionMemoryUsage> = Vec::new();
    for b in buckets {
        let (used_bytes, bucket_overlap, _, max_end) = merge_and_sum_intervals(&b.intervals);
        if !b.declared && used_bytes == 0 {
            continue;
        }
        if b.kind == MemoryRegionKind::Flash {
            all_internal_flash_intervals.extend_from_slice(&b.intervals);
            if bucket_overlap {
                has_flash_lma_overlap = true;
            }
            if !b.declared && used_bytes > 0 {
                has_undeclared_internal_flash = true;
            }
        } else if b.kind.is_internal_ram() {
            all_internal_ram_intervals.extend_from_slice(&b.intervals);
            if bucket_overlap {
                has_ram_vma_overlap = true;
            }
            if !b.declared && used_bytes > 0 {
                has_undeclared_internal_ram = true;
            }
        }

        let overflow_bytes = b.capacity_bytes.and_then(|cap| {
            let b_end = u128::from(b.origin) + u128::from(cap);
            let size_ov = used_bytes.saturating_sub(cap);
            let bound_ov = max_end.map_or(0, |me| {
                u64::try_from(me.saturating_sub(b_end)).unwrap_or(u64::MAX)
            });
            let ov = size_ov.max(bound_ov);
            (ov > 0).then_some(ov)
        });

        regions.push(RegionMemoryUsage {
            name: b.name,
            kind: b.kind,
            origin: b.origin,
            used_bytes,
            capacity_bytes: b.capacity_bytes,
            overflow_bytes,
        });
    }

    let (flash_used_bytes, cross_flash_overlap, _, _) =
        merge_and_sum_intervals(&all_internal_flash_intervals);
    if cross_flash_overlap {
        has_flash_lma_overlap = true;
    }
    let (ram_used_bytes, cross_ram_overlap, _, _) =
        merge_and_sum_intervals(&all_internal_ram_intervals);
    if cross_ram_overlap {
        has_ram_vma_overlap = true;
    }
    let (static_stack_heap_bytes, _, _, _) = merge_and_sum_intervals(&stack_heap_intervals);

    let internal_flash_regions: Vec<&RegionMemoryUsage> = regions
        .iter()
        .filter(|r| r.kind == MemoryRegionKind::Flash)
        .collect();
    let (flash_capacity_bytes, flash_overflow_bytes) = if internal_flash_regions.len() == 1
        && !has_undeclared_internal_flash
        && !has_external_flash_regions
        && !has_unmapped_lma
    {
        let r = internal_flash_regions[0];
        (r.capacity_bytes, r.overflow_bytes)
    } else {
        let total_ov: u64 = internal_flash_regions
            .iter()
            .filter_map(|r| r.overflow_bytes)
            .sum();
        (None, (total_ov > 0).then_some(total_ov))
    };

    let internal_ram_regions: Vec<&RegionMemoryUsage> = regions
        .iter()
        .filter(|r| r.kind.is_internal_ram())
        .collect();
    let has_discrete_ram_regions = internal_ram_regions.len() >= 2;
    let (ram_capacity_bytes, ram_overflow_bytes) =
        if internal_ram_regions.len() == 1 && !has_undeclared_internal_ram && !has_unmapped_vma {
            let r = internal_ram_regions[0];
            (r.capacity_bytes, r.overflow_bytes)
        } else {
            let total_ov: u64 = internal_ram_regions
                .iter()
                .filter_map(|r| r.overflow_bytes)
                .sum();
            (None, (total_ov > 0).then_some(total_ov))
        };

    let top_symbols = extract_top_symbols(
        &elf,
        &shdrs,
        &section_residency_by_index,
        &section_name_by_index,
        &dwarf_symbols,
        options.top_symbols_limit,
    );

    let armlink_program_size = options
        .build_output
        .as_deref()
        .and_then(parse_armlink_program_size);

    Some(FirmwareMemoryUsage {
        flash_used_bytes,
        flash_capacity_bytes,
        flash_overflow_bytes,
        ram_used_bytes,
        ram_capacity_bytes,
        ram_overflow_bytes,
        static_stack_heap_bytes,
        regions,
        has_discrete_ram_regions,
        has_external_flash_regions,
        has_unmapped_regions,
        has_flash_lma_overlap,
        has_ram_vma_overlap,
        load_segment_count,
        sections: sections_out,
        top_symbols,
        armlink_program_size,
        delta: None,
    })
}

fn is_non_resident_section(name: &[u8]) -> bool {
    name.starts_with(b".debug_")
        || name.starts_with(b".zdebug_")
        || matches!(
            name,
            b".comment" | b".symtab" | b".strtab" | b".shstrtab" | b".ARM.attributes"
        )
}

fn is_static_stack_or_heap_section(name: &str) -> bool {
    let lower = name.trim_start_matches('.').to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "_user_heap_stack"
            | "user_heap_stack"
            | "heap"
            | "stack"
            | "stack_dummy"
            | "heap_Mem"
            | "stack_mem"
            | "arm_lib_stack"
            | "arm_lib_heap"
            | "arm_lib_stackheap"
    )
}

/// Maps a section's file range `[sh_offset, sh_offset + sh_size)` against **all** overlapping `PT_LOAD`
/// program headers (handling multi-mapped load segments as well as partial segment coverage).
fn resolve_section_lma_intervals(
    sh: &RawShdr<'_>,
    load_segments: &[&RawPhdr],
) -> (Option<u64>, Vec<(u128, u128)>) {
    if sh.sh_type == SHT_NOBITS || sh.sh_size == 0 {
        return (None, Vec::new());
    }
    if load_segments.is_empty() {
        let s = u128::from(sh.sh_addr);
        return (Some(sh.sh_addr), vec![(s, s + u128::from(sh.sh_size))]);
    }
    let sh_file_start = u128::from(sh.sh_offset);
    let sh_file_end = sh_file_start + u128::from(sh.sh_size);

    let mut primary: Option<(u8, u64)> = None;
    let mut intervals: Vec<(u128, u128)> = Vec::new();

    for &seg in load_segments {
        if seg.p_filesz == 0 {
            continue;
        }
        let seg_file_start = u128::from(seg.p_offset);
        let seg_file_end = seg_file_start + u128::from(seg.p_filesz);
        let ov_start = sh_file_start.max(seg_file_start);
        let ov_end = sh_file_end.min(seg_file_end);
        if ov_start >= ov_end {
            continue;
        }
        let lma_start = u128::from(seg.p_paddr) + (ov_start - seg_file_start);
        let lma_end = lma_start + (ov_end - ov_start);
        intervals.push((lma_start, lma_end));

        let vma_matches = sh.sh_addr >= seg.p_vaddr
            && sh.sh_addr < seg.p_vaddr.saturating_add(seg.p_memsz.max(1));
        let rank = u8::from(vma_matches);
        if let Ok(lma_u64) = u64::try_from(lma_start)
            && primary.is_none_or(|(best_rank, _)| rank > best_rank)
        {
            primary = Some((rank, lma_u64));
        }
    }

    (primary.map(|(_, addr)| addr), intervals)
}

/// Validates and places the full half-open interval `[start, end)` into declared or inferred buckets.
fn place_half_open_interval(
    buckets: &mut Vec<RegionBucket>,
    start: u128,
    end: u128,
    is_writable_or_nobits: bool,
    is_lma: bool,
    machine: u16,
) -> IntervalPlacementResult {
    let mut res = IntervalPlacementResult::default();
    if start >= end {
        return res;
    }

    // 1a. Complete containment inside a single declared known-capacity bucket.
    for (idx, b) in buckets.iter().enumerate() {
        if !b.declared {
            continue;
        }
        if let Some(cap) = b.capacity_bytes
            && cap > 0
        {
            let b_start = u128::from(b.origin);
            let b_end = b_start + u128::from(cap);
            if start >= b_start && end <= b_end {
                res.placed.push((idx, start, end));
                return res;
            }
        }
    }

    // 1b. Complete coverage across two or more contiguous declared known-capacity buckets (e.g. dual Flash/SRAM banks).
    let mut declared_spans: Vec<(u128, u128, usize)> = buckets
        .iter()
        .enumerate()
        .filter_map(|(idx, b)| {
            if !b.declared {
                return None;
            }
            let cap = b.capacity_bytes.filter(|&c| c > 0)?;
            let bs = u128::from(b.origin);
            let be = bs + u128::from(cap);
            let ov_s = start.max(bs);
            let ov_e = end.min(be);
            (ov_s < ov_e).then_some((ov_s, ov_e, idx))
        })
        .collect();
    if declared_spans.len() >= 2 {
        declared_spans.sort_unstable_by_key(|&(s, e, _)| (s, e));
        let mut covered = start;
        let mut slices = Vec::with_capacity(declared_spans.len());
        for (s, e, idx) in declared_spans {
            if s > covered {
                break;
            }
            let sub_s = s.max(covered);
            if sub_s < e {
                slices.push((idx, sub_s, e));
                covered = e;
            }
        }
        if covered >= end {
            res.placed = slices;
            return res;
        }
    }

    let arch_win = arm_interval_window(start, end, is_writable_or_nobits, is_lma, machine);

    // 1c. Upper-bound overflow of a declared known-capacity bucket (or placement into a declared unknown-capacity bucket)
    //     within the same architectural bank (e.g. `0x0800_FF00..0x0801_0100` overflowing 64 KiB Flash `0x0800_0000..0x0801_0000`).
    if let Some((_, win_kind, win_origin, win_end)) = arch_win {
        let mut best_declared: Option<(usize, u128)> = None;
        for (idx, b) in buckets.iter().enumerate() {
            if !b.declared || !same_region_family(b.kind, win_kind) {
                continue;
            }
            let b_start = u128::from(b.origin);
            if b_start < win_origin || start < b_start || end > win_end {
                continue;
            }
            let dist = start - b_start;
            if best_declared.is_none_or(|(_, best_d)| dist < best_d) {
                best_declared = Some((idx, dist));
            }
        }
        if let Some((idx, _)) = best_declared {
            res.placed.push((idx, start, end));
            return res;
        }
    } else {
        // Non-standard custom declared region outside standard ARM windows: only match if `[start, end)` starts at/after
        // `b.origin` and does not cross the next declared region's origin (nor exceed a 64 MiB custom bank window).
        let mut sorted_origins: Vec<u128> = buckets
            .iter()
            .filter(|b| b.declared)
            .map(|b| u128::from(b.origin))
            .collect();
        sorted_origins.sort_unstable();
        sorted_origins.dedup();
        for (idx, b) in buckets.iter().enumerate() {
            if !b.declared {
                continue;
            }
            let b_start = u128::from(b.origin);
            if start < b_start {
                continue;
            }
            let next_origin = sorted_origins
                .iter()
                .copied()
                .find(|&o| o > b_start)
                .unwrap_or(b_start + 0x0400_0000);
            if end <= next_origin {
                res.placed.push((idx, start, end));
                return res;
            }
        }
    }

    // 2. Undeclared / unknown-capacity architectural bank (or interval starting below a declared sub-partition's origin):
    //    record in an undeclared (`capacity_bytes = None`) bucket so bytes are counted honestly while percentage is omitted.
    if let Some((win_name, win_kind, win_origin, _)) = arch_win {
        // Check if `[start, end)` partially overlaps a declared region from below (e.g. `0x0800_3F00..0x0800_4100`
        // when declared Flash starts at `0x0800_4000`): mark unmapped so known denominator is never used.
        let overlaps_declared_from_below = buckets.iter().any(|b| {
            b.declared
                && same_region_family(b.kind, win_kind)
                && start < u128::from(b.origin)
                && end > u128::from(b.origin)
        });
        if overlaps_declared_from_below {
            res.has_unmapped = true;
        }
        if let Some(idx) = buckets
            .iter()
            .position(|b| !b.declared && b.kind == win_kind && u128::from(b.origin) == win_origin)
        {
            res.placed.push((idx, start, end));
            return res;
        }
        let idx = buckets.len();
        buckets.push(RegionBucket {
            name: win_name.to_string(),
            kind: win_kind,
            origin: u64::try_from(win_origin).unwrap_or(0),
            capacity_bytes: None,
            intervals: Vec::new(),
            declared: false,
        });
        res.placed.push((idx, start, end));
        return res;
    }

    // 3. Interval crosses architectural window boundaries or lies in an unknown address space.
    //    If it started inside a declared known-capacity bucket and spilled past the entire architectural window,
    //    still record the overflow against that bucket AND flag `has_unmapped`.
    for (idx, b) in buckets.iter().enumerate() {
        if !b.declared {
            continue;
        }
        if let Some(cap) = b.capacity_bytes
            && cap > 0
        {
            let b_start = u128::from(b.origin);
            let b_end = b_start + u128::from(cap);
            if start >= b_start && start < b_end && end > b_end {
                res.placed.push((idx, start, end));
                break;
            }
        }
    }
    res.has_unmapped = true;
    res
}

fn same_region_family(a: MemoryRegionKind, b: MemoryRegionKind) -> bool {
    a == b || (a.is_internal_ram() && b.is_internal_ram())
}

/// Validates that the ENTIRE half-open interval `[start, end)` lies within a single ARM Cortex-M
/// architectural memory window `[win_origin, win_end)`.
fn arm_interval_window(
    start: u128,
    end: u128,
    is_writable_or_nobits: bool,
    is_lma: bool,
    machine: u16,
) -> Option<(&'static str, MemoryRegionKind, u128, u128)> {
    if machine != EM_ARM || start >= end {
        return None;
    }
    let (name, kind, win_origin, win_end) = match start {
        0x0800_0000..=0x0FFF_FFFF => ("FLASH", MemoryRegionKind::Flash, 0x0800_0000, 0x1000_0000),
        0x0000_0000..=0x07FF_FFFF => {
            if is_lma || !is_writable_or_nobits {
                (
                    "ITCM_FLASH",
                    MemoryRegionKind::Flash,
                    0x0000_0000,
                    0x0800_0000,
                )
            } else {
                ("ITCM_RAM", MemoryRegionKind::Ram, 0x0000_0000, 0x0800_0000)
            }
        }
        0x1000_0000..=0x1FFF_FFFF => ("CCMRAM", MemoryRegionKind::Ram, 0x1000_0000, 0x2000_0000),
        0x2000_0000..=0x23FF_FFFF => ("RAM", MemoryRegionKind::Ram, 0x2000_0000, 0x2400_0000),
        0x2400_0000..=0x2FFF_FFFF => ("AXI_SRAM", MemoryRegionKind::Ram, 0x2400_0000, 0x3000_0000),
        0x3000_0000..=0x37FF_FFFF => ("SRAM_D2", MemoryRegionKind::Ram, 0x3000_0000, 0x3800_0000),
        0x3800_0000..=0x3FFF_FFFF => ("SRAM_D3", MemoryRegionKind::Ram, 0x3800_0000, 0x4000_0000),
        0x6000_0000..=0x9FFF_FFFF => {
            if is_lma || !is_writable_or_nobits {
                (
                    "EXT_FLASH",
                    MemoryRegionKind::ExternalFlash,
                    0x6000_0000,
                    0xA000_0000,
                )
            } else {
                (
                    "EXT_RAM",
                    MemoryRegionKind::ExternalRam,
                    0x6000_0000,
                    0xA000_0000,
                )
            }
        }
        _ => return None,
    };
    (end <= win_end).then_some((name, kind, win_origin, win_end))
}

fn extract_top_symbols(
    elf: &ElfView<'_>,
    shdrs: &[RawShdr<'_>],
    section_residency: &HashMap<usize, SectionResidencyKind>,
    section_names: &HashMap<usize, String>,
    dwarf_symbols: &DwarfSymbolMap,
    limit: usize,
) -> Vec<ElfSymbolUsage> {
    if limit == 0 {
        return Vec::new();
    }
    let mut candidates: Vec<(ElfSymbolUsage, Option<String>)> = Vec::new();

    for symtab in shdrs.iter().filter(|s| s.sh_type == SHT_SYMTAB) {
        let Some(strtab_sh) = shdrs.get(symtab.sh_link as usize) else {
            continue;
        };
        let strtab = strtab_sh.data;
        let ent_size = if elf.is64 { 24usize } else { 16usize };
        let step = usize::try_from(symtab.sh_entsize)
            .ok()
            .filter(|&e| e >= ent_size)
            .unwrap_or(ent_size);
        let count = symtab.data.len() / step;

        let mut current_local_file: Option<String> = None;

        for idx in 0..count {
            let base = idx * step;
            let (st_name, st_value, st_size, st_info, st_shndx) = if elf.is64 {
                let Some(n) = rd_int(symtab.data, elf.le, base, 4) else {
                    continue;
                };
                let info = symtab.data[base + 4];
                let Some(shn) = rd_int(symtab.data, elf.le, base + 6, 2) else {
                    continue;
                };
                let Some(val) = rd_int(symtab.data, elf.le, base + 8, 8) else {
                    continue;
                };
                let Some(sz) = rd_int(symtab.data, elf.le, base + 16, 8) else {
                    continue;
                };
                (n as usize, val, sz, info, shn as u16)
            } else {
                let Some(n) = rd_int(symtab.data, elf.le, base, 4) else {
                    continue;
                };
                let Some(val) = rd_int(symtab.data, elf.le, base + 4, 4) else {
                    continue;
                };
                let Some(sz) = rd_int(symtab.data, elf.le, base + 8, 4) else {
                    continue;
                };
                let info = symtab.data[base + 12];
                let Some(shn) = rd_int(symtab.data, elf.le, base + 14, 2) else {
                    continue;
                };
                (n as usize, val, sz, info, shn as u16)
            };

            let st_bind = st_info >> 4;
            let st_type = st_info & 0x0f;

            if st_type == STT_FILE {
                current_local_file = cstr_at(strtab, st_name)
                    .filter(|b| !b.is_empty())
                    .map(decode_dwarf_bytes);
                continue;
            }
            if st_bind != STB_LOCAL {
                current_local_file = None;
            }

            let kind = match st_type {
                STT_FUNC => ElfSymbolKind::Function,
                STT_OBJECT => ElfSymbolKind::Object,
                _ => continue,
            };
            if st_size == 0 || st_shndx == SHN_UNDEF || st_shndx >= SHN_LORESERVE {
                continue;
            }
            let sec_idx = st_shndx as usize;
            let Some(&residency) = section_residency.get(&sec_idx) else {
                continue;
            };
            let Some(raw_name) = cstr_at(strtab, st_name) else {
                continue;
            };
            if raw_name.is_empty() || is_arm_mapping_symbol(raw_name) {
                continue;
            }
            let name = String::from_utf8_lossy(raw_name).into_owned();
            let clean_addr = if elf.machine == EM_ARM && kind == ElfSymbolKind::Function {
                st_value & !1
            } else {
                st_value
            };
            let (flash_bytes, ram_bytes) = match residency {
                SectionResidencyKind::FlashOnly => (st_size, 0),
                SectionResidencyKind::FlashAndRam => (st_size, st_size),
                SectionResidencyKind::RamOnly => (0, st_size),
                SectionResidencyKind::ExternalFlash | SectionResidencyKind::Other => (0, 0),
            };
            let section_name = section_names.get(&sec_idx).cloned().unwrap_or_default();

            candidates.push((
                ElfSymbolUsage {
                    name,
                    kind,
                    section_name,
                    address: clean_addr,
                    size_bytes: st_size,
                    flash_bytes,
                    ram_bytes,
                    source: None,
                },
                current_local_file.clone(),
            ));
        }
    }

    // Deduplicate identical `(address, kind, size_bytes, name)` aliases if present, keeping biggest footprint first.
    candidates.sort_by(|(a, _), (b, _)| {
        b.size_bytes
            .cmp(&a.size_bytes)
            .then_with(|| (b.flash_bytes + b.ram_bytes).cmp(&(a.flash_bytes + a.ram_bytes)))
            .then_with(|| a.address.cmp(&b.address))
            .then_with(|| a.name.cmp(&b.name))
    });

    let mut out: Vec<ElfSymbolUsage> = Vec::with_capacity(limit.min(candidates.len()));
    let mut seen: BTreeMap<(u64, u8, String), ()> = BTreeMap::new();
    for (mut sym, stt_file_hint) in candidates {
        let key_kind = match sym.kind {
            ElfSymbolKind::Function => 1,
            ElfSymbolKind::Object => 2,
        };
        if seen
            .insert((sym.address, key_kind, sym.name.clone()), ())
            .is_some()
        {
            continue;
        }

        if let Some((raw_path, line)) = dwarf_symbols.resolve(sym.address, &sym.name, sym.kind) {
            sym.source = Some(SymbolSourceLocation {
                file: clean_symbol_path_lexical(&raw_path),
                path_exists: false,
                line,
            });
        } else if let Some(hint) = stt_file_hint.filter(|h| !h.is_empty()) {
            sym.source = Some(SymbolSourceLocation {
                file: clean_symbol_path_lexical(Path::new(&hint)),
                path_exists: false,
                line: None,
            });
        }

        out.push(sym);
        if out.len() >= limit {
            break;
        }
    }

    out
}

fn is_arm_mapping_symbol(name: &[u8]) -> bool {
    matches!(name, b"$a" | b"$t" | b"$d" | b"$v")
        || name.starts_with(b"$a.")
        || name.starts_with(b"$t.")
        || name.starts_with(b"$d.")
        || name.starts_with(b"$v.")
}

fn clean_symbol_path_lexical(raw: &Path) -> PathBuf {
    let raw_str = raw.to_string_lossy();
    let unified = raw_str.replace(['/', '\\'], std::path::MAIN_SEPARATOR_STR);
    let clean = PathBuf::from(&unified);
    if clean.is_absolute() || starts_with_drive(&clean) {
        normalize_lexical_path(&clean)
    } else {
        clean
    }
}

fn resolve_symbol_path_with<F>(
    raw_str: &str,
    workspace_root: Option<&Path>,
    build_dir: Option<&Path>,
    is_file: &mut F,
) -> (PathBuf, bool)
where
    F: FnMut(&Path) -> bool,
{
    let primary = try_resolve_symbol_path_str(raw_str, workspace_root, build_dir, is_file);
    if primary.1 {
        return primary;
    }
    // Secondary recovery for rare GBK byte sequences (e.g. `目录` = C4 BF C2 BC) that were
    // accidentally valid 2-byte UTF-8 (`Ŀ¼`).
    if !raw_str.is_ascii() {
        let gbk_recovered = encoding_rs::GB18030
            .decode_without_bom_handling(raw_str.as_bytes())
            .0;
        if gbk_recovered != raw_str {
            let alt =
                try_resolve_symbol_path_str(&gbk_recovered, workspace_root, build_dir, is_file);
            if alt.1 {
                return alt;
            }
        }
    }
    primary
}

fn try_resolve_symbol_path_str<F>(
    raw_str: &str,
    workspace_root: Option<&Path>,
    build_dir: Option<&Path>,
    is_file: &mut F,
) -> (PathBuf, bool)
where
    F: FnMut(&Path) -> bool,
{
    let clean_raw = PathBuf::from(raw_str.replace(['/', '\\'], std::path::MAIN_SEPARATOR_STR));
    if clean_raw.is_absolute() || starts_with_drive(&clean_raw) {
        let norm = normalize_lexical_path(&clean_raw);
        let exists = is_file(&norm);
        return (norm, exists);
    }
    for base in [build_dir, workspace_root].into_iter().flatten() {
        let joined = normalize_lexical_path(&base.join(&clean_raw));
        if is_file(&joined) {
            return (joined, true);
        }
    }
    if let Some(ws) = workspace_root {
        let joined = normalize_lexical_path(&ws.join(&clean_raw));
        return (joined, false);
    }
    (normalize_lexical_path(&clean_raw), false)
}

/// Pure token-and-brace-aware scanner locating the 1-based C/C++ **definition** line of `symbol_name` in `text`.
///
/// Rejects comments, string/char literals, `#` preprocessor directives, `extern` declarations without
/// initializers, `typedef`s, function prototypes (`int foo(void);`), and expression references (`g_value++`,
/// `g_value = 1;`, `x = g_value;`, `call(g_value);`). Returns `None` when no confirmable definition exists.
pub fn find_c_symbol_definition_line(text: &str, symbol_name: &str) -> Option<u32> {
    find_c_symbol_definition_line_with_kind(text, symbol_name, None)
}

pub fn find_c_symbol_definition_line_with_kind(
    text: &str,
    symbol_name: &str,
    expected_kind: Option<ElfSymbolKind>,
) -> Option<u32> {
    let clean_sym = symbol_name.split('.').next().unwrap_or(symbol_name).trim();
    if clean_sym.is_empty() {
        return None;
    }

    let tokens = lex_c_tokens(text);
    if tokens.is_empty() {
        return None;
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum CScope {
        Transparent, // `extern "C" { ... }` or `namespace foo { ... }`
        Block,       // function body `{ ... }`
    }

    let mut scopes: Vec<CScope> = Vec::new();
    let mut stmt: Vec<CTok<'_>> = Vec::new();
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut rhs_or_type_brace_depth = 0usize;
    let mut seen_top_assign = false;

    let mut i = 0usize;
    while i < tokens.len() {
        let tok = tokens[i];
        i += 1;

        match tok.kind {
            CTokKind::Delim('(') if rhs_or_type_brace_depth == 0 => {
                paren_depth += 1;
                stmt.push(tok);
            }
            CTokKind::Delim(')') if rhs_or_type_brace_depth == 0 => {
                paren_depth = paren_depth.saturating_sub(1);
                stmt.push(tok);
            }
            CTokKind::Delim('[') if rhs_or_type_brace_depth == 0 => {
                bracket_depth += 1;
                stmt.push(tok);
            }
            CTokKind::Delim(']') if rhs_or_type_brace_depth == 0 => {
                bracket_depth = bracket_depth.saturating_sub(1);
                stmt.push(tok);
            }
            CTokKind::Delim('=')
                if paren_depth == 0 && bracket_depth == 0 && rhs_or_type_brace_depth == 0 =>
            {
                seen_top_assign = true;
                stmt.push(tok);
            }
            CTokKind::Delim(',')
                if paren_depth == 0 && bracket_depth == 0 && rhs_or_type_brace_depth == 0 =>
            {
                seen_top_assign = false;
                stmt.push(tok);
            }
            CTokKind::Delim('{') => {
                if rhs_or_type_brace_depth > 0 {
                    rhs_or_type_brace_depth += 1;
                    stmt.push(tok);
                    continue;
                }
                if paren_depth > 0
                    || bracket_depth > 0
                    || seen_top_assign
                    || is_aggregate_type_header(&stmt)
                {
                    rhs_or_type_brace_depth = 1;
                    stmt.push(tok);
                    continue;
                }
                // Top-level `{` not after `=` and not `struct/union/enum { ... }`:
                if is_transparent_scope_header(&stmt) {
                    scopes.push(CScope::Transparent);
                } else {
                    let in_file_scope = scopes.iter().all(|&s| s == CScope::Transparent);
                    if in_file_scope
                        && let Some(line) =
                            match_c_definition_in_stmt(&stmt, true, clean_sym, expected_kind, true)
                    {
                        return Some(line);
                    }
                    scopes.push(CScope::Block);
                }
                stmt.clear();
                paren_depth = 0;
                bracket_depth = 0;
                seen_top_assign = false;
            }
            CTokKind::Delim('}') => {
                if rhs_or_type_brace_depth > 0 {
                    rhs_or_type_brace_depth -= 1;
                    stmt.push(tok);
                    continue;
                }
                scopes.pop();
                stmt.clear();
                paren_depth = 0;
                bracket_depth = 0;
                seen_top_assign = false;
            }
            CTokKind::Delim(';')
                if paren_depth == 0 && bracket_depth == 0 && rhs_or_type_brace_depth == 0 =>
            {
                let in_file_scope = scopes.iter().all(|&s| s == CScope::Transparent);
                if let Some(line) = match_c_definition_in_stmt(
                    &stmt,
                    false,
                    clean_sym,
                    expected_kind,
                    in_file_scope,
                ) {
                    return Some(line);
                }
                stmt.clear();
                seen_top_assign = false;
            }
            _ => {
                stmt.push(tok);
            }
        }
    }

    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CTokKind {
    Ident,
    Literal,
    StringLit,
    Delim(char),
    Op,
}

#[derive(Clone, Copy, Debug)]
struct CTok<'a> {
    text: &'a str,
    kind: CTokKind,
    line: u32,
}

fn lex_c_tokens(text: &str) -> Vec<CTok<'_>> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut line = 1u32;
    let mut at_line_start = true;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            at_line_start = true;
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment `// ...`
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment `/* ... */`
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i < bytes.len() {
                if bytes[i] == b'\n' {
                    line += 1;
                    at_line_start = true;
                    i += 1;
                } else if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        // Preprocessor directive `# ...` (including `\` line continuations)
        if at_line_start && b == b'#' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                        line += 1;
                        i += 2;
                        continue;
                    } else if i + 2 < bytes.len() && bytes[i + 1] == b'\r' && bytes[i + 2] == b'\n'
                    {
                        line += 1;
                        i += 3;
                        continue;
                    }
                }
                if bytes[i] == b'\n' {
                    break;
                }
                i += 1;
            }
            continue;
        }

        at_line_start = false;

        // String or char literal
        if b == b'"' || b == b'\'' {
            let quote = b;
            let start = i;
            let tok_line = line;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                        line += 1;
                    }
                    i = (i + 2).min(bytes.len());
                    continue;
                }
                if bytes[i] == b'\n' {
                    line += 1;
                }
                let ch = bytes[i];
                i += 1;
                if ch == quote {
                    break;
                }
            }
            out.push(CTok {
                text: &text[start..i],
                kind: if quote == b'"' {
                    CTokKind::StringLit
                } else {
                    CTokKind::Literal
                },
                line: tok_line,
            });
            continue;
        }

        // Identifier
        if b.is_ascii_alphabetic() || b == b'_' || b == b'$' {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
            {
                i += 1;
            }
            out.push(CTok {
                text: &text[start..i],
                kind: CTokKind::Ident,
                line,
            });
            continue;
        }

        // Numeric literal
        if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.')
            {
                i += 1;
            }
            out.push(CTok {
                text: &text[start..i],
                kind: CTokKind::Literal,
                line,
            });
            continue;
        }

        // Two-char expression operators that must NOT be split into `=` or `*`
        if i + 1 < bytes.len() {
            let pair = &bytes[i..i + 2];
            if matches!(
                pair,
                b"++"
                    | b"--"
                    | b"->"
                    | b"=="
                    | b"!="
                    | b"<="
                    | b">="
                    | b"+="
                    | b"-="
                    | b"*="
                    | b"/="
                    | b"%="
                    | b"&="
                    | b"|="
                    | b"^="
                    | b"&&"
                    | b"||"
                    | b"<<"
                    | b">>"
                    | b"::"
            ) {
                out.push(CTok {
                    text: &text[i..i + 2],
                    kind: CTokKind::Op,
                    line,
                });
                i += 2;
                continue;
            }
        }

        if matches!(
            b,
            b'(' | b')' | b'[' | b']' | b'{' | b'}' | b';' | b',' | b'=' | b'*' | b'&'
        ) {
            out.push(CTok {
                text: &text[i..i + 1],
                kind: CTokKind::Delim(b as char),
                line,
            });
            i += 1;
            continue;
        }

        let ch_len = text[i..].chars().next().map_or(1, char::len_utf8);
        out.push(CTok {
            text: &text[i..i + ch_len],
            kind: CTokKind::Op,
            line,
        });
        i += ch_len;
    }

    out
}

fn is_transparent_scope_header(stmt: &[CTok<'_>]) -> bool {
    // `extern "C"` / `extern "C++"` or `namespace ...`
    if let Some(first) = stmt.first() {
        if first.kind == CTokKind::Ident && first.text == "namespace" {
            return true;
        }
        if first.kind == CTokKind::Ident
            && first.text == "extern"
            && stmt.len() == 2
            && stmt[1].kind == CTokKind::StringLit
        {
            return true;
        }
    }
    false
}

fn is_aggregate_type_header(stmt: &[CTok<'_>]) -> bool {
    // `struct [Tag] {`, `union [Tag] {`, `enum [class] [Tag] [: Base] {`
    let mut p = 0usize;
    let mut b = 0usize;
    for (idx, tok) in stmt.iter().enumerate() {
        match tok.kind {
            CTokKind::Delim('(') => p += 1,
            CTokKind::Delim(')') => p = p.saturating_sub(1),
            CTokKind::Delim('[') => b += 1,
            CTokKind::Delim(']') => b = b.saturating_sub(1),
            CTokKind::Ident
                if p == 0 && b == 0 && matches!(tok.text, "struct" | "union" | "enum") =>
            {
                // Aggregate body `{` if no `(` follows after `struct/union/enum` at top level
                let rest = &stmt[idx + 1..];
                if !rest.iter().any(|t| t.kind == CTokKind::Delim('(')) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn skip_paren_group(tokens: &[CTok<'_>], open_idx: usize) -> Option<usize> {
    if tokens.get(open_idx)?.kind != CTokKind::Delim('(') {
        return None;
    }
    let mut depth = 0usize;
    for (idx, t) in tokens.iter().enumerate().skip(open_idx) {
        match t.kind {
            CTokKind::Delim('(') => depth += 1,
            CTokKind::Delim(')') => {
                depth -= 1;
                if depth == 0 {
                    return Some(idx + 1);
                }
            }
            _ => {}
        }
    }
    None
}

fn match_c_definition_in_stmt(
    stmt: &[CTok<'_>],
    ends_with_body_brace: bool,
    target_ident: &str,
    expected_kind: Option<ElfSymbolKind>,
    in_file_scope: bool,
) -> Option<u32> {
    if stmt.is_empty() {
        return None;
    }

    // Strip leading compiler attributes/section macros (`__attribute__((...))`, `__declspec(...)`,
    // `alignas(...)`, `_Alignas(...)`, `PINARA_SECTION("...")`) while detecting `alias(...)` attributes.
    let has_alias_attr = stmt
        .iter()
        .any(|t| t.kind == CTokKind::Ident && matches!(t.text, "alias" | "__alias__"));

    let mut clean: Vec<CTok<'_>> = Vec::with_capacity(stmt.len());
    let mut idx = 0usize;
    while idx < stmt.len() {
        let t = stmt[idx];
        if t.kind == CTokKind::Ident
            && matches!(
                t.text,
                "__attribute__"
                    | "__attribute"
                    | "__declspec"
                    | "alignas"
                    | "_Alignas"
                    | "__asm"
                    | "__asm__"
            )
            && let Some(next_idx) = skip_paren_group(stmt, idx + 1)
        {
            idx = next_idx;
            continue;
        }
        // Uppercase macro with string literal argument before declaration (e.g. `PINARA_SECTION("RESET")`)
        if clean.is_empty()
            && t.kind == CTokKind::Ident
            && t.text
                .bytes()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
            && stmt
                .get(idx + 1)
                .is_some_and(|p| p.kind == CTokKind::Delim('('))
            && stmt
                .get(idx + 2)
                .is_some_and(|s| s.kind == CTokKind::StringLit)
            && let Some(next_idx) = skip_paren_group(stmt, idx + 1)
        {
            idx = next_idx;
            continue;
        }
        clean.push(t);
        idx += 1;
    }

    if clean.is_empty() {
        return None;
    }

    // Reject non-definition statements (`typedef`, control flow, `return`, etc.)
    if clean[0].kind == CTokKind::Ident
        && matches!(
            clean[0].text,
            "typedef"
                | "using"
                | "return"
                | "if"
                | "else"
                | "for"
                | "while"
                | "do"
                | "switch"
                | "case"
                | "default"
                | "goto"
                | "break"
                | "continue"
                | "sizeof"
        )
    {
        return None;
    }

    // Inside a function body (`!in_file_scope`), ONLY `static` local object definitions exist in ELF `.symtab`.
    let has_static = clean
        .iter()
        .take_while(|t| t.kind != CTokKind::Delim('='))
        .any(|t| t.kind == CTokKind::Ident && t.text == "static");
    if !in_file_scope && (!has_static || ends_with_body_brace) {
        return None;
    }

    let has_extern = clean
        .iter()
        .take_while(|t| t.kind != CTokKind::Delim('='))
        .any(|t| t.kind == CTokKind::Ident && t.text == "extern");

    // Walk top-level tokens of `clean` to find `target_ident` in a declarator position (never on RHS of `=` or inside `[...]`).
    let mut p_depth = 0usize;
    let mut b_depth = 0usize;
    let mut brace_depth = 0usize;
    let mut in_rhs = false;
    let mut has_leading_type_token = false;

    for (pos, tok) in clean.iter().enumerate() {
        match tok.kind {
            CTokKind::Delim('{') => {
                brace_depth += 1;
                if !in_rhs && p_depth == 0 && b_depth == 0 {
                    has_leading_type_token = true;
                }
                continue;
            }
            CTokKind::Delim('}') => {
                brace_depth = brace_depth.saturating_sub(1);
                continue;
            }
            _ if brace_depth > 0 => continue,
            CTokKind::Delim('(') => {
                p_depth += 1;
                continue;
            }
            CTokKind::Delim(')') => {
                p_depth = p_depth.saturating_sub(1);
                continue;
            }
            CTokKind::Delim('[') => {
                b_depth += 1;
                continue;
            }
            CTokKind::Delim(']') => {
                b_depth = b_depth.saturating_sub(1);
                continue;
            }
            CTokKind::Delim('=') if p_depth == 0 && b_depth == 0 => {
                in_rhs = true;
                continue;
            }
            CTokKind::Delim(',') if p_depth == 0 && b_depth == 0 => {
                in_rhs = false;
                continue;
            }
            _ => {}
        }

        if in_rhs || b_depth > 0 {
            continue;
        }

        if tok.kind == CTokKind::Ident && tok.text == target_ident {
            // Must be preceded by at least one type/storage/qualifier token (rejects `g_value++;`, `g_value = 1;`, `foo(g_value);`).
            if !has_leading_type_token {
                return None;
            }
            // If inside `(...)`, only valid for pointer-declarator syntax `(*target_ident)` at `p_depth == 1`.
            if p_depth > 1 {
                continue;
            }
            if p_depth == 1 {
                let prev_is_ptr = pos > 0
                    && matches!(
                        clean[pos - 1].kind,
                        CTokKind::Delim('*') | CTokKind::Delim('&')
                    );
                if !prev_is_ptr {
                    continue;
                }
            }
            // Previous token cannot be an expression operator (`.`, `->`, `++`, `+`, etc.)
            if pos > 0 && clean[pos - 1].kind == CTokKind::Op && clean[pos - 1].text != "::" {
                continue;
            }

            let mut after = pos + 1;
            if p_depth == 1 {
                while after < clean.len() && clean[after].kind != CTokKind::Delim(')') {
                    after += 1;
                }
                if after < clean.len() {
                    after += 1; // consume `)` of `(*sym)`
                }
            }

            if ends_with_body_brace {
                // Function definition: `type target_ident(params) ... {`
                if expected_kind == Some(ElfSymbolKind::Object) {
                    return None;
                }
                if clean
                    .get(after)
                    .is_some_and(|t| t.kind == CTokKind::Delim('('))
                {
                    return Some(tok.line);
                }
                return None;
            }

            // Statement ending in `;`:
            let next_tok = clean.get(after);
            match next_tok.map(|t| t.kind) {
                Some(CTokKind::Delim('(')) => {
                    // If `p_depth == 1` (`void (*fp)(void);`), this is a function-pointer variable!
                    if p_depth == 1 {
                        if expected_kind == Some(ElfSymbolKind::Function) {
                            return None;
                        }
                        let has_assign_for_decl = clean[after..]
                            .iter()
                            .take_while(|t| t.kind != CTokKind::Delim(','))
                            .any(|t| t.kind == CTokKind::Delim('='));
                        if has_extern && !has_assign_for_decl {
                            return None;
                        }
                        return Some(tok.line);
                    }
                    // Otherwise `type foo(params);` is a function prototype — ONLY a definition if it carries `alias("...")`!
                    if has_alias_attr && expected_kind != Some(ElfSymbolKind::Object) {
                        return Some(tok.line);
                    }
                    return None;
                }
                None
                | Some(CTokKind::Delim('['))
                | Some(CTokKind::Delim('='))
                | Some(CTokKind::Delim(',')) => {
                    if expected_kind == Some(ElfSymbolKind::Function) {
                        return None;
                    }
                    let has_assign_for_decl = clean[after..]
                        .iter()
                        .take_while(|t| t.kind != CTokKind::Delim(','))
                        .any(|t| t.kind == CTokKind::Delim('='));
                    if has_extern && !has_assign_for_decl {
                        return None;
                    }
                    return Some(tok.line);
                }
                _ => return None,
            }
        }

        if p_depth == 0
            && matches!(tok.kind, CTokKind::Ident)
            && !matches!(
                tok.text,
                "extern"
                    | "static"
                    | "inline"
                    | "__inline"
                    | "__inline__"
                    | "__forceinline"
                    | "__weak"
                    | "__packed"
                    | "__irq"
            )
        {
            has_leading_type_token = true;
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SynthSection<'a> {
        name: &'a str,
        sh_type: u32,
        sh_flags: u32,
        vma: u32,
        size: u32,
        link: u32,
        entsize: u32,
        data: &'a [u8],
    }

    struct SynthSegment {
        vaddr: u32,
        paddr: u32,
        first_section: usize,
        section_count: usize,
    }

    fn build_test_elf32(sections: &[SynthSection<'_>], segments: &[SynthSegment]) -> Vec<u8> {
        let phoff = if segments.is_empty() { 0u32 } else { 0x34u32 };
        let phnum = segments.len() as u16;
        let mut body = vec![0u8; 0x34 + segments.len() * 0x20];

        let mut shstr = vec![0u8];
        let mut name_offs = Vec::with_capacity(sections.len());
        for s in sections {
            name_offs.push(shstr.len() as u32);
            shstr.extend_from_slice(s.name.as_bytes());
            shstr.push(0);
        }
        let shstr_name = shstr.len() as u32;
        shstr.extend_from_slice(b".shstrtab\0");

        let mut sec_offsets = Vec::with_capacity(sections.len());
        for s in sections {
            while !body.len().is_multiple_of(4) {
                body.push(0);
            }
            let off = body.len() as u32;
            sec_offsets.push(off);
            if s.sh_type != SHT_NOBITS {
                body.extend_from_slice(s.data);
            }
        }

        for (seg_idx, seg) in segments.iter().enumerate() {
            let p_base = 0x34 + seg_idx * 0x20;
            let first_off = sec_offsets[seg.first_section];
            let mut filesz = 0u32;
            let mut memsz = 0u32;
            for idx in seg.first_section..seg.first_section + seg.section_count {
                let s = &sections[idx];
                if s.sh_type != SHT_NOBITS {
                    let end = (sec_offsets[idx] - first_off) + s.size;
                    filesz = filesz.max(end);
                }
                let mem_end = s.vma.saturating_sub(seg.vaddr) + s.size;
                memsz = memsz.max(mem_end);
            }
            body[p_base..p_base + 4].copy_from_slice(&PT_LOAD.to_le_bytes());
            body[p_base + 4..p_base + 8].copy_from_slice(&first_off.to_le_bytes());
            body[p_base + 8..p_base + 12].copy_from_slice(&seg.vaddr.to_le_bytes());
            body[p_base + 12..p_base + 16].copy_from_slice(&seg.paddr.to_le_bytes());
            body[p_base + 16..p_base + 20].copy_from_slice(&filesz.to_le_bytes());
            body[p_base + 20..p_base + 24].copy_from_slice(&memsz.to_le_bytes());
            body[p_base + 24..p_base + 28].copy_from_slice(&5u32.to_le_bytes());
            body[p_base + 28..p_base + 32].copy_from_slice(&4u32.to_le_bytes());
        }

        let shstr_off = body.len() as u32;
        body.extend_from_slice(&shstr);
        while !body.len().is_multiple_of(4) {
            body.push(0);
        }
        let shoff = body.len() as u32;
        let shnum = sections.len() as u16 + 2;

        let push_sh = |buf: &mut Vec<u8>,
                       name: u32,
                       ty: u32,
                       flags: u32,
                       addr: u32,
                       off: u32,
                       size: u32,
                       link: u32,
                       entsize: u32| {
            let mut e = [0u8; 0x28];
            e[0..4].copy_from_slice(&name.to_le_bytes());
            e[4..8].copy_from_slice(&ty.to_le_bytes());
            e[8..12].copy_from_slice(&flags.to_le_bytes());
            e[12..16].copy_from_slice(&addr.to_le_bytes());
            e[16..20].copy_from_slice(&off.to_le_bytes());
            e[20..24].copy_from_slice(&size.to_le_bytes());
            e[24..28].copy_from_slice(&link.to_le_bytes());
            e[36..40].copy_from_slice(&entsize.to_le_bytes());
            buf.extend_from_slice(&e);
        };

        push_sh(&mut body, 0, 0, 0, 0, 0, 0, 0, 0);
        for (i, s) in sections.iter().enumerate() {
            push_sh(
                &mut body,
                name_offs[i],
                s.sh_type,
                s.sh_flags,
                s.vma,
                sec_offsets[i],
                s.size,
                s.link,
                s.entsize,
            );
        }
        push_sh(
            &mut body,
            shstr_name,
            3,
            0,
            0,
            shstr_off,
            shstr.len() as u32,
            0,
            0,
        );

        body[0..4].copy_from_slice(b"\x7fELF");
        body[4] = 1;
        body[5] = 1;
        body[6] = 1;
        body[0x10..0x12].copy_from_slice(&2u16.to_le_bytes());
        body[0x12..0x14].copy_from_slice(&EM_ARM.to_le_bytes());
        body[0x14..0x18].copy_from_slice(&1u32.to_le_bytes());
        body[0x1C..0x20].copy_from_slice(&phoff.to_le_bytes());
        body[0x20..0x24].copy_from_slice(&shoff.to_le_bytes());
        body[0x28..0x2A].copy_from_slice(&0x34u16.to_le_bytes());
        body[0x2A..0x2C].copy_from_slice(&0x20u16.to_le_bytes());
        body[0x2C..0x2E].copy_from_slice(&phnum.to_le_bytes());
        body[0x2E..0x30].copy_from_slice(&0x28u16.to_le_bytes());
        body[0x30..0x32].copy_from_slice(&shnum.to_le_bytes());
        body[0x32..0x34].copy_from_slice(&(shnum - 1).to_le_bytes());
        body
    }

    #[allow(clippy::too_many_arguments)]
    fn push_elf32_sym(
        symtab: &mut Vec<u8>,
        strtab: &mut Vec<u8>,
        name: &str,
        value: u32,
        size: u32,
        bind: u8,
        ty: u8,
        shndx: u16,
    ) {
        let name_off = if name.is_empty() {
            0u32
        } else {
            let off = strtab.len() as u32;
            strtab.extend_from_slice(name.as_bytes());
            strtab.push(0);
            off
        };
        symtab.extend_from_slice(&name_off.to_le_bytes());
        symtab.extend_from_slice(&value.to_le_bytes());
        symtab.extend_from_slice(&size.to_le_bytes());
        symtab.push((bind << 4) | (ty & 0x0f));
        symtab.push(0);
        symtab.extend_from_slice(&shndx.to_le_bytes());
    }

    #[test]
    fn accounts_data_in_flash_and_ram_bss_in_ram_only_and_excludes_debug_sections() {
        let vec_bytes = vec![0xAA; 64];
        let text_bytes = vec![0xBB; 1024];
        let ro_bytes = vec![0xCC; 256];
        let data_bytes = vec![0xDD; 128];
        let debug_bytes = vec![0xEE; 8192];

        let mut strtab = vec![0u8];
        let mut symtab = vec![0u8; 16]; // STN_UNDEF
        push_elf32_sym(
            &mut symtab,
            &mut strtab,
            "main.c",
            0,
            0,
            0,
            STT_FILE,
            0xfff1,
        );
        push_elf32_sym(&mut symtab, &mut strtab, "$t", 0x0800_0040, 0, 0, 0, 2);
        push_elf32_sym(
            &mut symtab,
            &mut strtab,
            "control_loop",
            0x0800_0041, // Thumb bit 0 set
            640,
            1,
            STT_FUNC,
            2,
        );
        push_elf32_sym(
            &mut symtab,
            &mut strtab,
            "g_calib",
            0x2000_0000,
            128,
            1,
            STT_OBJECT,
            4,
        );
        push_elf32_sym(
            &mut symtab,
            &mut strtab,
            "g_dma_ring",
            0x2000_0080,
            512,
            0,
            STT_OBJECT,
            5,
        );

        let elf = build_test_elf32(
            &[
                SynthSection {
                    name: ".isr_vector",
                    sh_type: 1,
                    sh_flags: SHF_ALLOC as u32,
                    vma: 0x0800_0000,
                    size: 64,
                    link: 0,
                    entsize: 0,
                    data: &vec_bytes,
                },
                SynthSection {
                    name: ".text",
                    sh_type: 1,
                    sh_flags: (SHF_ALLOC | 0x4) as u32,
                    vma: 0x0800_0040,
                    size: 1024,
                    link: 0,
                    entsize: 0,
                    data: &text_bytes,
                },
                SynthSection {
                    name: ".rodata",
                    sh_type: 1,
                    sh_flags: SHF_ALLOC as u32,
                    vma: 0x0800_0440,
                    size: 256,
                    link: 0,
                    entsize: 0,
                    data: &ro_bytes,
                },
                // Section #4: `.data` VMA in SRAM (0x2000_0000), LMA in Flash (0x0800_0540)
                SynthSection {
                    name: ".data",
                    sh_type: 1,
                    sh_flags: (SHF_ALLOC | SHF_WRITE) as u32,
                    vma: 0x2000_0000,
                    size: 128,
                    link: 0,
                    entsize: 0,
                    data: &data_bytes,
                },
                // Section #5: `.bss` SHT_NOBITS in SRAM
                SynthSection {
                    name: ".bss",
                    sh_type: SHT_NOBITS,
                    sh_flags: (SHF_ALLOC | SHF_WRITE) as u32,
                    vma: 0x2000_0080,
                    size: 512,
                    link: 0,
                    entsize: 0,
                    data: &[],
                },
                // Section #6: `._user_heap_stack` static reservation in SRAM
                SynthSection {
                    name: "._user_heap_stack",
                    sh_type: SHT_NOBITS,
                    sh_flags: (SHF_ALLOC | SHF_WRITE) as u32,
                    vma: 0x2000_0280,
                    size: 1536,
                    link: 0,
                    entsize: 0,
                    data: &[],
                },
                // Non-resident debug & metadata sections (must contribute 0 to Flash/RAM)
                SynthSection {
                    name: ".debug_info",
                    sh_type: 1,
                    sh_flags: 0,
                    vma: 0,
                    size: 8192,
                    link: 0,
                    entsize: 0,
                    data: &debug_bytes,
                },
                // Section #8: `.strtab`
                SynthSection {
                    name: ".strtab",
                    sh_type: 3,
                    sh_flags: 0,
                    vma: 0,
                    size: strtab.len() as u32,
                    link: 0,
                    entsize: 0,
                    data: &strtab,
                },
                // Section #9: `.symtab` (sh_link = 8 -> `.strtab`)
                SynthSection {
                    name: ".symtab",
                    sh_type: SHT_SYMTAB,
                    sh_flags: 0,
                    vma: 0,
                    size: symtab.len() as u32,
                    link: 8,
                    entsize: 16,
                    data: &symtab,
                },
            ],
            &[
                SynthSegment {
                    vaddr: 0x0800_0000,
                    paddr: 0x0800_0000,
                    first_section: 0,
                    section_count: 3,
                },
                SynthSegment {
                    vaddr: 0x2000_0000,
                    paddr: 0x0800_0540, // LMA in Flash!
                    first_section: 3,
                    section_count: 3,
                },
            ],
        );

        let opts = ElfAnalyzeOptions {
            layout: MemoryLayoutSpec::stm32_known(64 * 1024, 20 * 1024),
            build_output: Some(
                "Linking...\nProgram Size: Code=1088 RO-data=256 RW-data=128 ZI-data=2048\nDone."
                    .to_string(),
            ),
            ..Default::default()
        };
        let usage = analyze_elf_memory_usage(&elf, &opts).expect("analyze ELF32");

        // Flash = 64 (.isr_vector) + 1024 (.text) + 256 (.rodata) + 128 (.data LMA) = 1472
        assert_eq!(usage.flash_used_bytes, 1472);
        assert_eq!(usage.flash_capacity_bytes, Some(65_536));
        assert_eq!(usage.flash_overflow_bytes, None);

        // RAM = 128 (.data VMA) + 512 (.bss) + 1536 (._user_heap_stack) = 2176
        assert_eq!(usage.ram_used_bytes, 2176);
        assert_eq!(usage.ram_capacity_bytes, Some(20_480));
        assert_eq!(usage.static_stack_heap_bytes, 1536);
        assert!(!usage.has_discrete_ram_regions);

        let prog = usage.armlink_program_size.expect("armlink Program Size");
        assert_eq!(prog.approx_flash_bytes(), 1472);
        assert_eq!(prog.ram_bytes(), 2176);

        // Top symbols ranked by size, Thumb bit cleared on `control_loop`, `$t` excluded.
        assert_eq!(usage.top_symbols.len(), 3);
        assert_eq!(usage.top_symbols[0].name, "control_loop");
        assert_eq!(usage.top_symbols[0].address, 0x0800_0040);
        assert_eq!(usage.top_symbols[0].flash_bytes, 640);
        assert_eq!(usage.top_symbols[0].ram_bytes, 0);

        assert_eq!(usage.top_symbols[1].name, "g_dma_ring");
        assert_eq!(usage.top_symbols[1].flash_bytes, 0);
        assert_eq!(usage.top_symbols[1].ram_bytes, 512);

        assert_eq!(usage.top_symbols[2].name, "g_calib");
        assert_eq!(usage.top_symbols[2].flash_bytes, 128);
        assert_eq!(usage.top_symbols[2].ram_bytes, 128);
    }

    #[test]
    fn handles_discrete_sram_ccmram_unknown_capacity_and_region_overflow_honestly() {
        let text_bytes = vec![0x11; 5000];
        let elf = build_test_elf32(
            &[
                SynthSection {
                    name: ".text",
                    sh_type: 1,
                    sh_flags: (SHF_ALLOC | 0x4) as u32,
                    vma: 0x0800_0000,
                    size: 5000,
                    link: 0,
                    entsize: 0,
                    data: &text_bytes,
                },
                SynthSection {
                    name: ".bss",
                    sh_type: SHT_NOBITS,
                    sh_flags: (SHF_ALLOC | SHF_WRITE) as u32,
                    vma: 0x2000_0000,
                    size: 4096,
                    link: 0,
                    entsize: 0,
                    data: &[],
                },
                SynthSection {
                    name: ".ccmram",
                    sh_type: SHT_NOBITS,
                    sh_flags: (SHF_ALLOC | SHF_WRITE) as u32,
                    vma: 0x1000_0000,
                    size: 2048,
                    link: 0,
                    entsize: 0,
                    data: &[],
                },
            ],
            &[SynthSegment {
                vaddr: 0x0800_0000,
                paddr: 0x0800_0000,
                first_section: 0,
                section_count: 1,
            }],
        );

        // 1. Unknown capacity + discrete SRAM & CCMRAM -> never fabricates denominator percentage.
        let unknown = analyze_elf_memory_usage(&elf, &ElfAnalyzeOptions::default()).unwrap();
        assert_eq!(unknown.flash_used_bytes, 5000);
        assert_eq!(unknown.flash_capacity_bytes, None);
        assert_eq!(unknown.flash_percent(), None);
        assert_eq!(unknown.ram_used_bytes, 6144);
        assert!(unknown.has_discrete_ram_regions);
        assert_eq!(unknown.ram_capacity_bytes, None);
        assert_eq!(unknown.ram_percent(), None);
        assert_eq!(unknown.discrete_ram_regions().len(), 2);

        // 2. Overflowing a 4 KiB Flash budget reports exact overflow (+904 B) and `Overflow` alert.
        let overflow_opts = ElfAnalyzeOptions {
            layout: MemoryLayoutSpec {
                regions: vec![
                    MemoryRegionSpec {
                        name: "FLASH".into(),
                        kind: MemoryRegionKind::Flash,
                        origin: 0x0800_0000,
                        capacity_bytes: Some(4096),
                    },
                    MemoryRegionSpec {
                        name: "SRAM1".into(),
                        kind: MemoryRegionKind::Ram,
                        origin: 0x2000_0000,
                        capacity_bytes: Some(16 * 1024),
                    },
                    MemoryRegionSpec {
                        name: "CCMRAM".into(),
                        kind: MemoryRegionKind::Ram,
                        origin: 0x1000_0000,
                        capacity_bytes: Some(8 * 1024),
                    },
                ],
            },
            ..Default::default()
        };
        let ov = analyze_elf_memory_usage(&elf, &overflow_opts).unwrap();
        assert_eq!(ov.flash_overflow_bytes, Some(904));
        assert_eq!(ov.flash_alert(), MemoryAlertLevel::Overflow);
        // Discrete RAM keeps unified `ram_capacity_bytes == None` while each region retains its own capacity.
        assert!(ov.has_discrete_ram_regions);
        assert_eq!(ov.ram_capacity_bytes, None);
        let discrete = ov.discrete_ram_regions();
        assert_eq!(discrete[0].capacity_bytes, Some(16 * 1024));
        assert_eq!(discrete[1].capacity_bytes, Some(8 * 1024));
    }

    #[test]
    fn parses_gnu_ld_and_keil_armlink_overflow_diagnostics() {
        let log = "\
Error: L6220E: Load region LR_IROM1 size (70000 bytes) exceeds limit (65536 bytes).
Error: L6406E: No space in execution regions with .ANY selector matching app.o(.bss.big_ring).
Error: L6407E: Sections of aggregate size 0x1800 bytes could not fit into .ANY selector(s).
arm-none-eabi/bin/ld.exe: region `RAM' overflowed by 2048 bytes";

        let reports = extract_linker_overflows(&DiagnosticCollection::default(), log);
        assert_eq!(reports.len(), 3);
        assert_eq!(reports[0].region.as_deref(), Some("LR_IROM1"));
        assert_eq!(reports[0].overflow_bytes, Some(4464));
        assert_eq!(reports[1].section.as_deref(), Some(".bss.big_ring"));
        assert_eq!(reports[1].overflow_bytes, Some(0x1800));
        assert_eq!(reports[2].region.as_deref(), Some("RAM"));
        assert_eq!(reports[2].overflow_bytes, Some(2048));
    }

    #[test]
    fn rejects_oversize_or_corrupt_zlib_and_bounds_malformed_dwarf_and_c_line_scan() {
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write as _;

        // 1. Zip-bomb payload (actual 4096 B > declared 64 B) and corrupt Adler-32 must be rejected cleanly.
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(&vec![0xAB; 4096]).unwrap();
        let compressed_4k = enc.finish().unwrap();
        assert!(zlib_decompress_bounded(&compressed_4k, 64).is_none());

        let mut bad_adler = compressed_4k.clone();
        let last = bad_adler.len() - 1;
        bad_adler[last] ^= 0xFF;
        assert!(zlib_decompress_bounded(&bad_adler, 4096).is_none());
        assert_eq!(
            zlib_decompress_bounded(&compressed_4k, 4096)
                .as_deref()
                .map(<[u8]>::len),
            Some(4096)
        );

        // 2. Bogus ELF header counts (phnum/shnum = 65535) and truncated DWARF sections never panic.
        let mut bogus_elf = vec![0u8; 64];
        bogus_elf[..4].copy_from_slice(b"\x7fELF");
        bogus_elf[4] = 1;
        bogus_elf[5] = 1;
        bogus_elf[0x12] = EM_ARM as u8;
        bogus_elf[0x1C..0x20].copy_from_slice(&52u32.to_le_bytes());
        bogus_elf[0x2A..0x2C].copy_from_slice(&32u16.to_le_bytes());
        bogus_elf[0x2C..0x2E].copy_from_slice(&65535u16.to_le_bytes());
        assert!(analyze_elf_memory_usage(&bogus_elf, &ElfAnalyzeOptions::default()).is_none());
        assert!(!inspect_elf_debug_info(&bogus_elf).sections_parsed);

        let corrupt_dwarf = build_test_elf32(
            &[
                SynthSection {
                    name: ".debug_info",
                    sh_type: 1,
                    sh_flags: 0,
                    vma: 0,
                    size: 16,
                    link: 0,
                    entsize: 0,
                    data: &[
                        0x0c, 0, 0, 0, 3, 0, 0, 0, 0, 0, 4, 1, 0xff, 0xff, 0xff, 0x7f,
                    ],
                },
                SynthSection {
                    name: ".debug_abbrev",
                    sh_type: 1,
                    sh_flags: 0,
                    vma: 0,
                    size: 5,
                    link: 0,
                    entsize: 0,
                    data: &[1, 0x11, 1, 0x03, 0x16],
                },
            ],
            &[],
        );
        let info = inspect_elf_debug_info(&corrupt_dwarf);
        assert!(info.sections_parsed);

        // 3. C symbol definition scanner skips comments, prototypes, `extern` declarations, and expression references (`g_value++`).
        let src = "\
/* g_isr_vector fake comment */
// volatile uint32_t g_isr_vector = 0;
extern const void *g_isr_vector[];
extern int g_value;
int main(void);
void touch_ref(void) {
    g_value++;
    g_value = 42;
}
PINARA_SECTION(\"RESET\")
const void *g_isr_vector[16] = { 0 };
int main(void) {
    static uint32_t s_hits = 1;
    return (int)s_hits;
}
";
        assert_eq!(find_c_symbol_definition_line(src, "g_isr_vector"), Some(11));
        assert_eq!(find_c_symbol_definition_line(src, "main"), Some(12));
        assert_eq!(find_c_symbol_definition_line(src, "s_hits.0"), Some(13));
        assert_eq!(find_c_symbol_definition_line(src, "g_value"), None);
    }

    #[test]
    fn validates_half_open_flash_tail_overflow_ram_overlays_and_multi_pt_load_mappings() {
        let block_512 = vec![0xA5; 512];
        // 1. 64 KiB Flash (`0x0800_0000..0x0801_0000`): a 512 B load range at `0x0800_FF00..0x0801_0100`
        //    overflows the upper bound by 256 B even though total bytes (512 B) < 64 KiB; percentage is omitted.
        let tail_overflow_elf = build_test_elf32(
            &[SynthSection {
                name: ".tail_flash",
                sh_type: 1,
                sh_flags: SHF_ALLOC as u32,
                vma: 0x0800_FF00,
                size: 512,
                link: 0,
                entsize: 0,
                data: &block_512,
            }],
            &[SynthSegment {
                vaddr: 0x0800_FF00,
                paddr: 0x0800_FF00,
                first_section: 0,
                section_count: 1,
            }],
        );
        let tail_usage = analyze_elf_memory_usage(
            &tail_overflow_elf,
            &ElfAnalyzeOptions {
                layout: MemoryLayoutSpec::stm32_known(64 * 1024, 20 * 1024),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(tail_usage.flash_used_bytes, 512);
        assert_eq!(tail_usage.flash_capacity_bytes, Some(64 * 1024));
        assert_eq!(tail_usage.flash_overflow_bytes, Some(256));
        assert_eq!(tail_usage.flash_alert(), MemoryAlertLevel::Overflow);
        assert_eq!(tail_usage.flash_percent(), None);

        // 2. RAM `OVERLAY` sections sharing VMA `[0x2000_0000, 0x2000_0400)` and `[0x2000_0000, 0x2000_0600)`
        //    plus a single file section mapped into TWO distinct `PT_LOAD` Flash addresses (`0x0800_0000` & `0x0800_4000`).
        let shared_256 = vec![0x5A; 256];
        let overlay_elf = build_test_elf32(
            &[
                SynthSection {
                    name: ".dual_loaded",
                    sh_type: 1,
                    sh_flags: SHF_ALLOC as u32,
                    vma: 0x0800_0000,
                    size: 256,
                    link: 0,
                    entsize: 0,
                    data: &shared_256,
                },
                SynthSection {
                    name: ".ovly0",
                    sh_type: SHT_NOBITS,
                    sh_flags: (SHF_ALLOC | SHF_WRITE) as u32,
                    vma: 0x2000_0000,
                    size: 1024,
                    link: 0,
                    entsize: 0,
                    data: &[],
                },
                SynthSection {
                    name: ".ovly1",
                    sh_type: SHT_NOBITS,
                    sh_flags: (SHF_ALLOC | SHF_WRITE) as u32,
                    vma: 0x2000_0000,
                    size: 1536,
                    link: 0,
                    entsize: 0,
                    data: &[],
                },
            ],
            &[
                SynthSegment {
                    vaddr: 0x0800_0000,
                    paddr: 0x0800_0000,
                    first_section: 0,
                    section_count: 1,
                },
                SynthSegment {
                    vaddr: 0x0800_4000,
                    paddr: 0x0800_4000,
                    first_section: 0,
                    section_count: 1,
                },
            ],
        );
        let ov_usage = analyze_elf_memory_usage(
            &overlay_elf,
            &ElfAnalyzeOptions {
                layout: MemoryLayoutSpec::stm32_known(64 * 1024, 20 * 1024),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(ov_usage.flash_used_bytes, 512);
        assert_eq!(ov_usage.sections[0].flash_bytes, 512);
        assert_eq!(ov_usage.ram_used_bytes, 1536);
        assert!(ov_usage.has_ram_vma_overlap);
        assert!(!ov_usage.has_flash_lma_overlap);

        // 3. Load segment starting below declared sub-partition (`0x0800_0000` vs declared `0x0800_4000..0x0801_0000`)
        //    cannot be proven inside the declared region, so percentage is omitted.
        let sub_partition_usage = analyze_elf_memory_usage(
            &overlay_elf,
            &ElfAnalyzeOptions {
                layout: MemoryLayoutSpec {
                    regions: vec![
                        MemoryRegionSpec {
                            name: "APP_FLASH".into(),
                            kind: MemoryRegionKind::Flash,
                            origin: 0x0800_4000,
                            capacity_bytes: Some(48 * 1024),
                        },
                        MemoryRegionSpec {
                            name: "RAM".into(),
                            kind: MemoryRegionKind::Ram,
                            origin: 0x2000_0000,
                            capacity_bytes: Some(20 * 1024),
                        },
                    ],
                },
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(sub_partition_usage.flash_used_bytes, 512);
        assert_eq!(sub_partition_usage.flash_capacity_bytes, None);
        assert_eq!(sub_partition_usage.flash_percent(), None);
    }
}
