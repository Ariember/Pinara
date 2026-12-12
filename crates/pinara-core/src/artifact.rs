use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::build::BuildTargetIdentity;
use crate::build::parse_elf_header_bytes;
use crate::elf_size::{FirmwareMemoryUsage, inspect_elf_debug_info};
use crate::workspace::FilePathKey;

pub const BUILD_ARTIFACT_SCHEMA_VERSION: u32 = 1;

const PT_LOAD: u64 = 1;

/// Format of the firmware image actually programmed into target Flash (`D2-02`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgramImageFormat {
    #[default]
    Elf,
    IntelHex,
    RawBin,
}

/// Alias keeping `[flash] image_format` and A2/D2-02 callers unified on `ProgramImageFormat`.
pub type FlashImageFormat = ProgramImageFormat;

impl ProgramImageFormat {
    pub const fn snapshot_extension(self) -> &'static str {
        match self {
            Self::Elf => "elf",
            Self::IntelHex => "hex",
            Self::RawBin => "bin",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Elf => "ELF/AXF",
            Self::IntelHex => "HEX",
            Self::RawBin => "BIN",
        }
    }

    pub const fn openocd_type(self) -> &'static str {
        match self {
            Self::Elf => "elf",
            Self::IntelHex => "ihex",
            Self::RawBin => "bin",
        }
    }

    pub fn infer_from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "bin" => Some(Self::RawBin),
            "hex" | "ihex" => Some(Self::IntelHex),
            "elf" | "axf" | "out" => Some(Self::Elf),
            _ => None,
        }
    }
}

/// Optional derived/signed programming image (`.bin` / `.hex` / post-processed `.elf`) bound to
/// the same build record while `snapshot_elf_path` continues to serve GDB DWARF symbols (§5.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramImageSnapshot {
    pub format: ProgramImageFormat,
    pub original_image_path: PathBuf,
    pub snapshot_image_path: PathBuf,
    pub image_sha256: String,
    pub image_byte_len: u64,
    /// Load base address required when `format == ProgramImageFormat::RawBin` (e.g. `0x0800_0000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_address: Option<u64>,
}

/// Alias keeping A2/D2-02 callers unified on `ProgramImageSnapshot`.
pub type BoundFlashImage = ProgramImageSnapshot;

impl ProgramImageSnapshot {
    pub fn validate_meta(&self) -> Result<(), String> {
        if self.format == ProgramImageFormat::RawBin && self.base_address.is_none() {
            return Err(crate::tr!("core.flash.err_raw_bin_missing_base_addr").to_string());
        }
        if self.image_byte_len == 0 {
            return Err(crate::tr!("core.flash.err_flash_image_empty").to_string());
        }
        if self.image_sha256.trim().is_empty() {
            return Err(crate::tr!("core.flash.err_flash_image_missing_hash").to_string());
        }
        Ok(())
    }
}

/// Validates the raw byte contents of a candidate programming image before snapshotting or flashing.
pub fn validate_flash_image_bytes(
    format: ProgramImageFormat,
    base_address: Option<u64>,
    bytes: &[u8],
) -> Result<(), String> {
    if bytes.is_empty() {
        return Err(crate::tr!("core.flash.err_flash_image_empty").to_string());
    }
    match format {
        ProgramImageFormat::RawBin => {
            if base_address.is_none() {
                return Err(crate::tr!("core.flash.err_raw_bin_missing_base_addr").to_string());
            }
            Ok(())
        }
        ProgramImageFormat::IntelHex => parse_intel_hex_segments(bytes).map(|_| ()),
        ProgramImageFormat::Elf => {
            let hdr = parse_elf_header_bytes(bytes)
                .ok_or_else(|| crate::tr!("core.flash.err_flash_image_invalid_elf").to_string())?;
            if hdr.is_64bit || hdr.machine != 40 {
                return Err(crate::tr!(
                    "core.flash.err_flash_image_not_arm32",
                    machine = hdr.machine_name
                ));
            }
            Ok(())
        }
    }
}

/// Validates that `bytes` represent a well-formed Intel HEX image ending with an EOF record (`01`).
pub fn is_valid_intel_hex(bytes: &[u8]) -> bool {
    parse_intel_hex_segments(bytes).is_ok()
}

pub fn parse_intel_hex_segments(bytes: &[u8]) -> Result<Vec<ProgramMemorySegment>, String> {
    let mut upper_base = 0u64;
    let mut segments: Vec<ProgramMemorySegment> = Vec::new();
    let text = std::str::from_utf8(bytes)
        .map_err(|_| crate::tr!("core.flash.err_intel_hex_invalid_utf8").to_string())?;
    let mut record_count = 0usize;
    let mut saw_eof = false;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if saw_eof {
            return Err(crate::tr!("core.flash.err_intel_hex_bad_record").to_string());
        }
        let Some(hex) = line.strip_prefix(':') else {
            return Err(crate::tr!("core.flash.err_intel_hex_bad_record").to_string());
        };
        if hex.len() < 10 || !hex.len().is_multiple_of(2) {
            return Err(crate::tr!("core.flash.err_intel_hex_bad_record").to_string());
        }
        let mut sum = 0u8;
        let mut parsed = Vec::with_capacity(hex.len() / 2);
        for pair in hex.as_bytes().as_chunks::<2>().0 {
            let s = std::str::from_utf8(pair)
                .map_err(|_| crate::tr!("core.flash.err_intel_hex_bad_record").to_string())?;
            let b = u8::from_str_radix(s, 16)
                .map_err(|_| crate::tr!("core.flash.err_intel_hex_bad_record").to_string())?;
            sum = sum.wrapping_add(b);
            parsed.push(b);
        }
        let byte_count = parsed[0] as usize;
        if parsed.len() != 5 + byte_count || sum != 0 {
            return Err(crate::tr!("core.flash.err_intel_hex_checksum").to_string());
        }
        record_count += 1;
        let addr_is_zero = parsed[1] == 0 && parsed[2] == 0;
        match parsed[3] {
            0x00 => {
                if byte_count > 0 {
                    let address =
                        upper_base + u64::from(u16::from_be_bytes([parsed[1], parsed[2]]));
                    let payload = &parsed[4..4 + byte_count];
                    if let Some(last) = segments.last_mut()
                        && last.address + last.bytes.len() as u64 == address
                    {
                        last.bytes.extend_from_slice(payload);
                    } else {
                        segments.push(ProgramMemorySegment {
                            address,
                            bytes: payload.to_vec(),
                        });
                    }
                }
            }
            0x01 => {
                if byte_count != 0 || !addr_is_zero {
                    return Err(crate::tr!("core.flash.err_intel_hex_bad_record").to_string());
                }
                saw_eof = true;
            }
            0x02 | 0x04 => {
                if byte_count != 2 || !addr_is_zero {
                    return Err(crate::tr!("core.flash.err_intel_hex_bad_record").to_string());
                }
                let upper = u64::from(u16::from_be_bytes([parsed[4], parsed[5]]));
                upper_base = upper << if parsed[3] == 2 { 4 } else { 16 };
            }
            0x03 | 0x05 => {
                if byte_count != 4 || !addr_is_zero {
                    return Err(crate::tr!("core.flash.err_intel_hex_bad_record").to_string());
                }
            }
            _ => {
                return Err(crate::tr!("core.flash.err_intel_hex_bad_record").to_string());
            }
        }
    }
    if record_count == 0 || !saw_eof {
        return Err(crate::tr!("core.flash.err_intel_hex_missing_eof").to_string());
    }
    if segments.is_empty() {
        return Err(crate::tr!("core.flash.err_intel_hex_empty_data").to_string());
    }
    Ok(segments)
}

/// Borrowed view describing which file bytes should be written to Flash vs loaded for symbols.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramImageRef<'a> {
    pub format: ProgramImageFormat,
    pub path: &'a Path,
    pub sha256: &'a str,
    pub byte_len: u64,
    pub base_address: Option<u64>,
    pub is_separate_from_symbols: bool,
}

/// One loadable ELF program header (`PT_LOAD`) parsed from an ARM firmware ELF/AXF (§5.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElfLoadSegment {
    pub index: u32,
    pub file_offset: u64,
    /// Virtual / execution address (VMA, e.g. `0x2000_0000` for `.data` / `RW_IRAM1`).
    pub vaddr: u64,
    /// Physical / load address (LMA, e.g. `0x0800_xxxx` in Flash where init image resides).
    pub paddr: u64,
    /// Number of initialized bytes present in the image (`0` for pure ZI / `.bss` / `UNINIT`).
    pub file_size: u64,
    /// Runtime memory size (`mem_size >= file_size`).
    pub mem_size: u64,
    pub flags: u32,
}

impl ElfLoadSegment {
    pub fn has_loadable_bytes(&self) -> bool {
        self.file_size > 0
    }

    pub fn load_end_address(&self) -> u64 {
        self.paddr.saturating_add(self.file_size)
    }
}

/// Specific reason why a `BuildArtifact` cannot start full source-level GDB debugging (`D2-02`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DebugUnavailableReason {
    ModifiedDuringBuild,
    SectionsUnparsed,
    UnsupportedCompressedDebug,
    SplitDebugReference,
    /// ELF/AXF has symbols or `.debug_info`, but lacks `.debug_line` source line tables (e.g. Release `.axf`).
    /// Allowed for Flash & Verify, blocked for source-level single-step debugging.
    MissingDebugLine,
    MissingDebugInfo,
}

/// Pinara's record of one successful build. `artifact_id` is Pinara's record ID, NOT a firmware
/// runtime build ID. Flash/debug must use `symbol_elf_path()` / `program_image_ref()`, never `original_elf_path`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildArtifact {
    pub schema_version: u32,
    pub artifact_id: String,
    /// Persistent workspace identity (runtime `WorkspaceId` is per-session and not stable).
    pub workspace_root: PathBuf,
    /// Cross-provider target identity (`B2-01`). Optional on disk so legacy v1 CMake records
    /// deserialize without migration errors and resolve via `effective_target_identity()`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_identity: Option<BuildTargetIdentity>,
    pub target_id: Option<String>,
    pub target_name: Option<String>,
    pub configure_preset: String,
    /// Effective build configuration name (e.g. CMake `--config` / `CMAKE_BUILD_TYPE`, Keil TargetName, Make goal).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_configuration: Option<String>,
    pub toolchain_fingerprint: String,
    pub build_directory: PathBuf,
    pub original_elf_path: PathBuf,
    pub snapshot_elf_path: PathBuf,
    pub elf_sha256: String,
    pub elf_byte_len: u64,
    pub build_started_at_ms: u64,
    pub build_finished_at_ms: u64,
    pub source_state: SourceStateSummary,
    pub configuration_digest: String,
    pub debug_info: ElfDebugInfo,
    pub diagnostics: DiagnosticsSummary,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub load_segments: Vec<ElfLoadSegment>,
    /// Optional derived/signed programming image (`.bin`/`.hex`/`.elf`) bound alongside the symbol `.elf`/`.axf`.
    #[serde(
        default,
        alias = "flash_image",
        skip_serializing_if = "Option::is_none"
    )]
    pub program_image: Option<ProgramImageSnapshot>,
    /// Static Flash/RAM LMA/VMA breakdown, Top 30 symbols, `armlink` summary, and same-target `Δ`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_usage: Option<FirmwareMemoryUsage>,
}

impl BuildArtifact {
    /// True only when valid embedded DWARF (`.debug_info` + `.debug_line`) is present in the ELF/AXF itself;
    /// split `.dwo`/debuglink ELFs, unsupported compressed sections, and line-less Release `.axf`s return false.
    pub fn supports_full_source_debug(&self) -> bool {
        self.debug_info.has_debug_info
            && self.debug_info.has_debug_line
            && !self.debug_info.split_debug_reference
            && !self.debug_info.unsupported_compression
    }

    /// Structured diagnosis when full source-level GDB debugging is unavailable.
    pub fn debug_unavailable_reason(&self) -> Option<DebugUnavailableReason> {
        if self.source_state.modified_during_build {
            return Some(DebugUnavailableReason::ModifiedDuringBuild);
        }
        if !self.debug_info.sections_parsed {
            return Some(DebugUnavailableReason::SectionsUnparsed);
        }
        if self.debug_info.unsupported_compression {
            return Some(DebugUnavailableReason::UnsupportedCompressedDebug);
        }
        if self.debug_info.split_debug_reference {
            return Some(DebugUnavailableReason::SplitDebugReference);
        }
        if (self.debug_info.has_debug_info || self.debug_info.has_symtab)
            && !self.debug_info.has_debug_line
        {
            return Some(DebugUnavailableReason::MissingDebugLine);
        }
        if !self.debug_info.has_debug_info {
            return Some(DebugUnavailableReason::MissingDebugInfo);
        }
        None
    }

    /// Explains why source-level GDB debugging is disabled while independent flashing may still run.
    pub fn source_debug_unavailable_reason(&self) -> Option<&'static str> {
        Some(match self.debug_unavailable_reason()? {
            DebugUnavailableReason::ModifiedDuringBuild => {
                crate::tr!("devices.flash.err_source_modified_during_build")
            }
            DebugUnavailableReason::SplitDebugReference => {
                crate::tr!("core.flash.debug_unavailable_split_dwarf")
            }
            DebugUnavailableReason::UnsupportedCompressedDebug => {
                crate::tr!("devices.debug.err_unsupported_compressed_dwarf")
            }
            DebugUnavailableReason::MissingDebugLine => {
                crate::tr!("core.flash.debug_unavailable_no_line_table")
            }
            DebugUnavailableReason::SectionsUnparsed | DebugUnavailableReason::MissingDebugInfo => {
                crate::tr!("devices.debug.err_rebuild_with_dwarf")
            }
        })
    }

    /// Immutable ELF/AXF snapshot path always passed to `arm-none-eabi-gdb` for DWARF symbols.
    pub fn symbol_elf_path(&self) -> &Path {
        &self.snapshot_elf_path
    }

    /// Immutable image descriptor passed to Flash write & verification commands across all backends.
    pub fn program_image_ref(&self) -> ProgramImageRef<'_> {
        match &self.program_image {
            Some(img) => ProgramImageRef {
                format: img.format,
                path: &img.snapshot_image_path,
                sha256: &img.image_sha256,
                byte_len: img.image_byte_len,
                base_address: img.base_address,
                is_separate_from_symbols: img.format != ProgramImageFormat::Elf
                    || img.snapshot_image_path != self.snapshot_elf_path,
            },
            None => ProgramImageRef {
                format: ProgramImageFormat::Elf,
                path: &self.snapshot_elf_path,
                sha256: &self.elf_sha256,
                byte_len: self.elf_byte_len,
                base_address: None,
                is_separate_from_symbols: false,
            },
        }
    }

    /// Snapshot image actually written to target Flash and verified.
    pub fn write_image_path(&self) -> &Path {
        self.program_image_ref().path
    }

    pub fn write_image_sha256(&self) -> &str {
        self.program_image_ref().sha256
    }

    pub fn write_image_byte_len(&self) -> u64 {
        self.program_image_ref().byte_len
    }

    pub fn write_image_format(&self) -> ProgramImageFormat {
        self.program_image_ref().format
    }

    pub fn write_image_base_address(&self) -> Option<u64> {
        self.program_image_ref().base_address
    }

    pub fn has_separate_flash_image(&self) -> bool {
        self.program_image_ref().is_separate_from_symbols
    }

    /// True when `other` represents the exact same workspace, preset, effective configuration,
    /// toolchain identity, and target for computing same-target Flash/RAM `Δ` and paired-image reuse (`A2-01` / `D2-02`).
    pub fn matches_target_of(&self, other: &Self) -> bool {
        if FilePathKey::from_path(&self.workspace_root)
            != FilePathKey::from_path(&other.workspace_root)
        {
            return false;
        }
        if !self.matches_target_identity(&other.effective_target_identity()) {
            return false;
        }
        if self.configure_preset != other.configure_preset {
            return false;
        }
        if self.build_configuration != other.build_configuration {
            return false;
        }
        if self.configuration_digest != other.configuration_digest {
            return false;
        }
        if self.toolchain_fingerprint != other.toolchain_fingerprint {
            return false;
        }
        if let (Some(id_a), Some(id_b)) = (&self.target_id, &other.target_id)
            && id_a != id_b
        {
            return false;
        }
        match (&self.target_name, &other.target_name) {
            (Some(a), Some(b)) => a == b,
            (None, None) => self.target_id == other.target_id,
            _ => false,
        }
    }

    /// Returns the stored `BuildTargetIdentity` or synthesizes the legacy CMake identity
    /// (`CMakeLists.txt` + `<configure_preset>::<target_name>`) for v0.1 records.
    pub fn effective_target_identity(&self) -> BuildTargetIdentity {
        self.target_identity.clone().unwrap_or_else(|| {
            BuildTargetIdentity::for_cmake(&self.configure_preset, self.target_name.as_deref())
        })
    }

    /// Verifies that this artifact belongs to `active_target_identity` (§3.1 unified admission).
    pub fn matches_target_identity(&self, active_target_identity: &BuildTargetIdentity) -> bool {
        self.effective_target_identity()
            .matches(active_target_identity)
    }

    /// Returns all `PT_LOAD` segments carrying non-zero initialized file payload (`file_size > 0`).
    pub fn loadable_segments(&self) -> Vec<&ElfLoadSegment> {
        self.load_segments
            .iter()
            .filter(|seg| seg.has_loadable_bytes())
            .collect()
    }

    /// Sum of `file_size` across all non-empty `PT_LOAD` segments.
    pub fn total_loadable_bytes(&self) -> u64 {
        self.load_segments
            .iter()
            .filter(|seg| seg.has_loadable_bytes())
            .map(|seg| seg.file_size)
            .sum()
    }
}

/// What Pinara can observe about source state; this does NOT prove every build input.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceStateSummary {
    pub configured_this_run: bool,
    /// Workspace sources were edited/changed on disk while the build ran: image may be inconsistent.
    pub modified_during_build: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticsSummary {
    pub warning_lines: u32,
    pub error_lines: u32,
}

impl DiagnosticsSummary {
    /// Counts GCC/Clang/Keil AC5/AC6/linker warning and error lines in raw build output.
    pub fn from_output(text: &str) -> Self {
        let mut summary = Self::default();
        for line in text.lines() {
            let lower = line.to_ascii_lowercase();
            if lower.contains("warning:") {
                summary.warning_lines += 1;
            } else if lower.contains("error:") {
                summary.error_lines += 1;
            }
        }
        summary
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElfDebugInfo {
    /// Section headers were parsed; when false the other flags are unknown (treated as absent).
    pub sections_parsed: bool,
    pub has_debug_info: bool,
    pub has_debug_line: bool,
    /// True when an ELF symbol table (`.symtab` / `SHT_SYMTAB`) is present.
    #[serde(default)]
    pub has_symtab: bool,
    /// Sorted, deduplicated DWARF versions observed across valid `.debug_info` / `.zdebug_info` CUs (2..=5).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dwarf_versions: Vec<u8>,
    /// True when any debug section uses `SHF_COMPRESSED` (`0x800`) or `.zdebug_*` compression.
    #[serde(default)]
    pub has_compressed_debug: bool,
    /// True when a compressed debug section uses an unsupported codec or fails integrity decompression.
    #[serde(default)]
    pub unsupported_compression: bool,
    /// ELF references separate debug info (`.gnu_debuglink`, `*.dwo`, `DW_UT_skeleton`, or `DW_AT_(GNU_)dwo_name`).
    pub split_debug_reference: bool,
}

impl ElfDebugInfo {
    /// Human-readable DWARF capability tag (e.g. `"DWARF v4"`, `"DWARF v3/v4+z"`).
    pub fn dwarf_badge_label(&self) -> Option<String> {
        if self.dwarf_versions.is_empty() {
            return None;
        }
        let versions = self
            .dwarf_versions
            .iter()
            .map(|v| format!("v{v}"))
            .collect::<Vec<_>>()
            .join("/");
        if self.has_compressed_debug {
            Some(format!("DWARF {versions}+z"))
        } else {
            Some(format!("DWARF {versions}"))
        }
    }
}

/// Inspects ELF section headers and DWARF unit headers for embedded DWARF v2-v5, compressed debug sections
/// (`SHF_COMPRESSED` / `.zdebug_*`), `.symtab`, and split-debug references.
/// Returns `sections_parsed = false` for malformed/truncated input instead of panicking.
pub fn inspect_elf_debug_sections(bytes: &[u8]) -> ElfDebugInfo {
    inspect_elf_debug_info(bytes)
}

/// Parses ELF `PT_LOAD` program headers (supporting multi-region scatter-loaded Keil `.axf` and GCC ELFs).
/// Returns an empty vector if the input is malformed or any loadable segment exceeds file bounds.
pub fn inspect_elf_load_segments(bytes: &[u8]) -> Vec<ElfLoadSegment> {
    let Some((is64, le)) = parse_elf_ident(bytes) else {
        return Vec::new();
    };
    let rd = |off: usize, len: usize| read_elf_int(bytes, off, len, le);
    let Some((phoff, phentsize, phnum)) = (|| {
        if is64 {
            Some((rd(0x20, 8)?, rd(0x36, 2)?, rd(0x38, 2)?))
        } else {
            Some((rd(0x1C, 4)?, rd(0x2A, 2)?, rd(0x2C, 2)?))
        }
    })() else {
        return Vec::new();
    };
    if phoff == 0 || phnum == 0 {
        return Vec::new();
    }
    let min_phentsize = if is64 { 0x38 } else { 0x20 };
    if phentsize < min_phentsize {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut load_index = 0u32;
    for idx in 0..phnum {
        let Some(offset_bytes) = idx.checked_mul(phentsize) else {
            return Vec::new();
        };
        let Some(base_u64) = phoff.checked_add(offset_bytes) else {
            return Vec::new();
        };
        let Ok(base) = usize::try_from(base_u64) else {
            return Vec::new();
        };
        let Some(p_type) = rd(base, 4) else {
            return Vec::new();
        };
        if p_type != PT_LOAD {
            continue;
        }
        let parsed = if is64 {
            (|| {
                let flags = rd(base + 4, 4)? as u32;
                let file_offset = rd(base + 8, 8)?;
                let vaddr = rd(base + 0x10, 8)?;
                let paddr = rd(base + 0x18, 8)?;
                let file_size = rd(base + 0x20, 8)?;
                let mem_size = rd(base + 0x28, 8)?;
                Some((file_offset, vaddr, paddr, file_size, mem_size, flags))
            })()
        } else {
            (|| {
                let file_offset = rd(base + 4, 4)?;
                let vaddr = rd(base + 8, 4)?;
                let paddr = rd(base + 0x0C, 4)?;
                let file_size = rd(base + 0x10, 4)?;
                let mem_size = rd(base + 0x14, 4)?;
                let flags = rd(base + 0x18, 4)? as u32;
                Some((file_offset, vaddr, paddr, file_size, mem_size, flags))
            })()
        };
        let Some((file_offset, vaddr, paddr, file_size, mem_size, flags)) = parsed else {
            return Vec::new();
        };
        if file_size > 0 {
            let Ok(off_usize) = usize::try_from(file_offset) else {
                return Vec::new();
            };
            let Ok(sz_usize) = usize::try_from(file_size) else {
                return Vec::new();
            };
            let Some(end) = off_usize.checked_add(sz_usize) else {
                return Vec::new();
            };
            if end > bytes.len() {
                return Vec::new();
            }
        }
        out.push(ElfLoadSegment {
            index: load_index,
            file_offset,
            vaddr,
            paddr,
            file_size,
            mem_size,
            flags,
        });
        load_index += 1;
    }
    out
}

/// Contiguous initialized payload slice expected in target memory after programming.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramMemorySegment {
    pub address: u64,
    pub bytes: Vec<u8>,
}

/// Extracts the exact loadable memory payloads (`(address, bytes)`) from a raw `.bin`, `.hex`, or `.elf`/`.axf` image.
pub fn extract_program_image_segments_from_bytes(
    format: ProgramImageFormat,
    base_address: Option<u64>,
    bytes: &[u8],
) -> Result<Vec<ProgramMemorySegment>, String> {
    match format {
        ProgramImageFormat::RawBin => {
            let addr = base_address.ok_or_else(|| {
                crate::tr!("core.flash.err_raw_bin_requires_base_address").to_string()
            })?;
            if bytes.is_empty() {
                return Err("Raw binary image is empty".into());
            }
            Ok(vec![ProgramMemorySegment {
                address: addr,
                bytes: bytes.to_vec(),
            }])
        }
        ProgramImageFormat::IntelHex => parse_intel_hex_segments(bytes),
        ProgramImageFormat::Elf => {
            let phdrs = inspect_elf_load_segments(bytes);
            let mut out = Vec::new();
            for seg in phdrs.into_iter().filter(|s| s.has_loadable_bytes()) {
                let start = usize::try_from(seg.file_offset)
                    .map_err(|_| "ELF segment offset overflow".to_string())?;
                let len = usize::try_from(seg.file_size)
                    .map_err(|_| "ELF segment size overflow".to_string())?;
                let end = start
                    .checked_add(len)
                    .filter(|&e| e <= bytes.len())
                    .ok_or_else(|| "ELF segment exceeds file bounds".to_string())?;
                out.push(ProgramMemorySegment {
                    address: seg.paddr,
                    bytes: bytes[start..end].to_vec(),
                });
            }
            if out.is_empty() {
                return Err("ELF image contains zero loadable PT_LOAD bytes".into());
            }
            Ok(out)
        }
    }
}

fn parse_elf_ident(bytes: &[u8]) -> Option<(bool, bool)> {
    if bytes.len() < 0x34 || &bytes[..4] != b"\x7fELF" {
        return None;
    }
    let is64 = match bytes[4] {
        1 => false,
        2 => true,
        _ => return None,
    };
    let le = match bytes[5] {
        1 => true,
        2 => false,
        _ => return None,
    };
    Some((is64, le))
}

fn read_elf_int(bytes: &[u8], off: usize, len: usize, le: bool) -> Option<u64> {
    let s = bytes.get(off..off.checked_add(len)?)?;
    let mut v = 0u64;
    for i in 0..len {
        let b = if le { s[len - 1 - i] } else { s[i] };
        v = (v << 8) | u64::from(b);
    }
    Some(v)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Builds a minimal little-endian ELF32 with the given `(name, sh_flags, data)` sections.
    pub(crate) fn synth_elf32_with_flags(sections: &[(&str, u32, &[u8])]) -> Vec<u8> {
        let mut shstr = vec![0u8];
        let mut name_offs = Vec::new();
        for (name, _, _) in sections {
            name_offs.push(shstr.len() as u32);
            shstr.extend_from_slice(name.as_bytes());
            shstr.push(0);
        }
        let shstr_name = shstr.len() as u32;
        shstr.extend_from_slice(b".shstrtab\0");

        let mut body = vec![0u8; 0x34];
        let mut placed = Vec::new();
        for (_, flags, data) in sections {
            placed.push((body.len() as u32, data.len() as u32, *flags));
            body.extend_from_slice(data);
        }
        let shstr_off = body.len() as u32;
        body.extend_from_slice(&shstr);
        let shoff = body.len() as u32;
        let shnum = sections.len() as u16 + 2;

        let mut sh = |name: u32, ty: u32, flags: u32, off: u32, size: u32| {
            let mut e = [0u8; 0x28];
            e[0..4].copy_from_slice(&name.to_le_bytes());
            e[4..8].copy_from_slice(&ty.to_le_bytes());
            e[8..12].copy_from_slice(&flags.to_le_bytes());
            e[0x10..0x14].copy_from_slice(&off.to_le_bytes());
            e[0x14..0x18].copy_from_slice(&size.to_le_bytes());
            body.extend_from_slice(&e);
        };
        sh(0, 0, 0, 0, 0);
        for (i, (off, size, flags)) in placed.iter().enumerate() {
            sh(name_offs[i], 1, *flags, *off, *size);
        }
        sh(shstr_name, 3, 0, shstr_off, shstr.len() as u32);

        body[..4].copy_from_slice(b"\x7fELF");
        body[4] = 1;
        body[5] = 1;
        body[6] = 1;
        body[0x12..0x14].copy_from_slice(&40u16.to_le_bytes()); // EM_ARM
        body[0x20..0x24].copy_from_slice(&shoff.to_le_bytes());
        body[0x2E..0x30].copy_from_slice(&0x28u16.to_le_bytes());
        body[0x30..0x32].copy_from_slice(&shnum.to_le_bytes());
        body[0x32..0x34].copy_from_slice(&(shnum - 1).to_le_bytes());
        body
    }

    pub(crate) fn synth_elf32(sections: &[(&str, &[u8])]) -> Vec<u8> {
        let flagged: Vec<(&str, u32, &[u8])> = sections.iter().map(|&(n, d)| (n, 0, d)).collect();
        synth_elf32_with_flags(&flagged)
    }

    /// Builds a valid minimal `.debug_info` CU + `.debug_abbrev` for DWARF v2/v3/v4/v5.
    fn synth_dwarf_cu(version: u16, unit_type_v5: u8, with_dwo_attr: bool) -> (Vec<u8>, Vec<u8>) {
        // Abbrev #1: DW_TAG_compile_unit (0x11), no children, optional DW_AT_GNU_dwo_name (0x2130) DW_FORM_string (0x08).
        let mut abbrev = vec![1u8, 0x11, 0x00];
        if with_dwo_attr {
            abbrev.extend_from_slice(&[0xb0, 0x42, 0x08]); // ULEB128(0x2130), DW_FORM_string
        }
        abbrev.extend_from_slice(&[0, 0, 0]);

        let mut cu_body = Vec::new();
        cu_body.extend_from_slice(&version.to_le_bytes());
        if version >= 5 {
            cu_body.push(unit_type_v5);
            cu_body.push(4); // address_size
            cu_body.extend_from_slice(&0u32.to_le_bytes()); // debug_abbrev_offset
            if matches!(unit_type_v5, 0x04 | 0x05) {
                cu_body.extend_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes()); // dwo_id
            }
        } else {
            cu_body.extend_from_slice(&0u32.to_le_bytes()); // debug_abbrev_offset
            cu_body.push(4); // address_size
        }
        cu_body.push(1); // DIE abbrev code #1
        if with_dwo_attr {
            cu_body.extend_from_slice(b"main.dwo\0");
        }

        let mut info = Vec::with_capacity(4 + cu_body.len());
        info.extend_from_slice(&(cu_body.len() as u32).to_le_bytes());
        info.extend_from_slice(&cu_body);
        (info, abbrev)
    }

    /// Builds a minimal `.debug_line` unit header WITHOUT any line program instructions.
    fn synth_dwarf_line_header_only(version: u16) -> Vec<u8> {
        synth_dwarf_line_inner(version, false)
    }

    /// Builds a valid minimal `.debug_line` unit (header + non-empty file entry + executed line row) for DWARF v2..=v5.
    fn synth_dwarf_line(version: u16) -> Vec<u8> {
        synth_dwarf_line_inner(version, true)
    }

    fn synth_dwarf_line_inner(version: u16, with_program: bool) -> Vec<u8> {
        let mut hdr = Vec::new();
        hdr.push(2); // min_inst_len
        if version >= 4 {
            hdr.push(1); // max_ops_per_inst
        }
        hdr.push(1); // default_is_stmt
        hdr.push((-5i8) as u8); // line_base
        hdr.push(14); // line_range
        hdr.push(5); // opcode_base (standard opcodes 1..=4: copy, advance_pc, advance_line, set_file)
        hdr.extend_from_slice(&[0, 1, 1, 1]); // std_opcode_lengths[1..=4]
        if version >= 5 {
            hdr.push(1); // directory_entry_format_count = 1
            hdr.extend_from_slice(&[1, 0x08]); // DW_LNCT_path (1), DW_FORM_string (0x08)
            hdr.push(1); // directories_count = 1
            hdr.extend_from_slice(b"src\0");
            hdr.push(1); // file_name_entry_format_count = 1
            hdr.extend_from_slice(&[1, 0x08]); // DW_LNCT_path (1), DW_FORM_string (0x08)
            hdr.push(1); // file_names_count = 1 (index 0)
            hdr.extend_from_slice(b"main.c\0");
        } else {
            hdr.push(0); // end include_directories
            hdr.extend_from_slice(b"main.c\0\x00\x00\x00");
            hdr.push(0); // end file_names
        }

        let mut prog = Vec::new();
        if with_program {
            if version >= 5 {
                prog.extend_from_slice(&[4, 0]); // DW_LNS_set_file(0)
            }
            // DW_LNE_set_address(0x0800_0040), DW_LNS_copy, DW_LNS_advance_pc(2), DW_LNE_end_sequence
            prog.extend_from_slice(&[0, 5, 2, 0x40, 0x00, 0x00, 0x08]);
            prog.push(1); // DW_LNS_copy (line = 1)
            prog.extend_from_slice(&[2, 2]); // DW_LNS_advance_pc(2 * 2 = 4 bytes)
            prog.extend_from_slice(&[0, 1, 1]); // DW_LNE_end_sequence
        }

        let mut unit = Vec::new();
        unit.extend_from_slice(&version.to_le_bytes());
        if version >= 5 {
            unit.push(4); // address_size
            unit.push(0); // segment_selector_size
        }
        unit.extend_from_slice(&(hdr.len() as u32).to_le_bytes());
        unit.extend_from_slice(&hdr);
        unit.extend_from_slice(&prog);

        let mut out = Vec::with_capacity(4 + unit.len());
        out.extend_from_slice(&(unit.len() as u32).to_le_bytes());
        out.extend_from_slice(&unit);
        out
    }

    /// Wraps raw payload in a valid RFC 1950 + RFC 1951 stored-block zlib stream (test helper).
    fn wrap_zlib_stored(raw: &[u8]) -> Vec<u8> {
        assert!(raw.len() <= u16::MAX as usize);
        let len = raw.len() as u16;
        let nlen = !len;
        let mut z = Vec::with_capacity(raw.len() + 11);
        z.extend_from_slice(&[0x78, 0x01]); // zlib header (CMF=0x78, FLG=0x01)
        z.push(0x01); // BFINAL=1, BTYPE=00 (stored)
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&nlen.to_le_bytes());
        z.extend_from_slice(raw);
        let mut s1 = 1u32;
        let mut s2 = 0u32;
        for &b in raw {
            s1 = (s1 + u32::from(b)) % 65_521;
            s2 = (s2 + s1) % 65_521;
        }
        z.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());
        z
    }

    #[test]
    fn detects_dwarf_v2_to_v5_compressed_sections_split_dwarf_and_rejects_bogus_sections() {
        for version in [2u16, 3, 4, 5] {
            let (di, ab) = synth_dwarf_cu(version, 0x01, false);
            let dl = synth_dwarf_line(version);
            let parsed = inspect_elf_debug_sections(&synth_elf32(&[
                (".text", b"\x00\xbf"),
                (".debug_info", &di),
                (".debug_abbrev", &ab),
                (".debug_line", &dl),
            ]));
            assert!(parsed.sections_parsed && parsed.has_debug_info && parsed.has_debug_line);
            assert_eq!(parsed.dwarf_versions, vec![version as u8]);
            assert!(!parsed.has_compressed_debug);
            assert!(!parsed.split_debug_reference);
        }

        // SHF_COMPRESSED (ELF32_Chdr + zlib) on DWARF-4 + legacy GNU `.zdebug_line`
        let (di4, ab4) = synth_dwarf_cu(4, 0x01, false);
        let dl4 = synth_dwarf_line(4);
        let mut shf_comp_di = Vec::new();
        shf_comp_di.extend_from_slice(&1u32.to_le_bytes()); // ELFCOMPRESS_ZLIB
        shf_comp_di.extend_from_slice(&(di4.len() as u32).to_le_bytes());
        shf_comp_di.extend_from_slice(&1u32.to_le_bytes());
        shf_comp_di.extend_from_slice(&wrap_zlib_stored(&di4));

        let mut zdebug_dl = Vec::from(&b"ZLIB"[..]);
        zdebug_dl.extend_from_slice(&(dl4.len() as u64).to_be_bytes());
        zdebug_dl.extend_from_slice(&wrap_zlib_stored(&dl4));

        let compressed = inspect_elf_debug_sections(&synth_elf32_with_flags(&[
            (".text", 0x6, b"\x00\xbf"),
            (".debug_info", 0x800, &shf_comp_di),
            (".debug_abbrev", 0, &ab4),
            (".zdebug_line", 0, &zdebug_dl),
        ]));
        assert!(compressed.has_debug_info && compressed.has_debug_line);
        assert!(compressed.has_compressed_debug && !compressed.unsupported_compression);
        assert_eq!(compressed.dwarf_versions, vec![4]);
        assert_eq!(
            compressed.dwarf_badge_label().as_deref(),
            Some("DWARF v4+z")
        );

        // Unsupported compression codec (e.g. ch_type = 2 ZSTD) must flag `unsupported_compression`
        let mut zstd_di = Vec::new();
        zstd_di.extend_from_slice(&2u32.to_le_bytes()); // ELFCOMPRESS_ZSTD
        zstd_di.extend_from_slice(&32u32.to_le_bytes());
        zstd_di.extend_from_slice(&1u32.to_le_bytes());
        zstd_di.extend_from_slice(b"not-zlib");
        let unsup = inspect_elf_debug_sections(&synth_elf32_with_flags(&[
            (".debug_info", 0x800, &zstd_di),
            (".debug_line", 0, &dl4),
        ]));
        assert!(unsup.has_compressed_debug && unsup.unsupported_compression);

        // Split DWARF via DWARF-4 `DW_AT_GNU_dwo_name` AND via DWARF-5 `DW_UT_skeleton`
        let (split_di4, split_ab4) = synth_dwarf_cu(4, 0x01, true);
        let split4 = inspect_elf_debug_sections(&synth_elf32(&[
            (".debug_info", &split_di4),
            (".debug_abbrev", &split_ab4),
            (".debug_line", &dl4),
        ]));
        assert!(split4.has_debug_info && split4.split_debug_reference);

        let (skel_di5, skel_ab5) = synth_dwarf_cu(5, 0x04, false);
        let split5 = inspect_elf_debug_sections(&synth_elf32(&[
            (".debug_info", &skel_di5),
            (".debug_abbrev", &skel_ab5),
            (".debug_line", &synth_dwarf_line(5)),
        ]));
        assert!(split5.has_debug_info && split5.split_debug_reference);

        // Bogus 2-byte `.debug_info` / `.debug_line` without valid DWARF headers is NOT accepted as DWARF
        let bogus = inspect_elf_debug_sections(&synth_elf32(&[
            (".text", b"\x00\xbf"),
            (".debug_info", b"cu"),
            (".debug_line", b"ln"),
        ]));
        assert!(bogus.sections_parsed);
        assert!(!bogus.has_debug_info && !bogus.has_debug_line);
        assert!(bogus.dwarf_versions.is_empty());

        let linked = inspect_elf_debug_sections(&synth_elf32(&[(".gnu_debuglink", b"x.debug\0")]));
        assert!(linked.split_debug_reference);

        // Header-only `.debug_line` (empty line program) preserves `dwarf_versions` for display
        // but is NOT eligible for source-level debugging (`has_debug_line == false`).
        let empty_prog = inspect_elf_debug_sections(&synth_elf32(&[
            (".debug_info", &di4),
            (".debug_abbrev", &ab4),
            (".debug_line", &synth_dwarf_line_header_only(4)),
        ]));
        assert_eq!(empty_prog.dwarf_versions, vec![4]);
        assert!(empty_prog.has_debug_info && !empty_prog.has_debug_line);

        // CU header without a readable `.debug_abbrev` table preserves `dwarf_versions` for display
        // but sets `has_debug_info == false`.
        let missing_abbrev = inspect_elf_debug_sections(&synth_elf32(&[
            (".debug_info", &di4),
            (".debug_line", &dl4),
        ]));
        assert_eq!(missing_abbrev.dwarf_versions, vec![4]);
        assert!(!missing_abbrev.has_debug_info && missing_abbrev.has_debug_line);

        // Corrupt compressed `.debug_line_str` (`SHF_COMPRESSED`) must NOT be skipped by debug preflight.
        let (di5, ab5) = synth_dwarf_cu(5, 0x01, false);
        let dl5 = synth_dwarf_line(5);
        let mut corrupt_line_str = Vec::new();
        corrupt_line_str.extend_from_slice(&1u32.to_le_bytes()); // ELFCOMPRESS_ZLIB
        corrupt_line_str.extend_from_slice(&16u32.to_le_bytes());
        corrupt_line_str.extend_from_slice(&1u32.to_le_bytes());
        corrupt_line_str.extend_from_slice(b"\x78\x01corrupt-zlib-stream");
        let bad_line_str = inspect_elf_debug_sections(&synth_elf32_with_flags(&[
            (".debug_info", 0, &di5),
            (".debug_abbrev", 0, &ab5),
            (".debug_line", 0, &dl5),
            (".debug_line_str", 0x800, &corrupt_line_str),
        ]));
        assert!(bad_line_str.has_compressed_debug && bad_line_str.unsupported_compression);

        let mut truncated = synth_elf32(&[(".debug_info", &di4)]);
        truncated.truncate(truncated.len() - 30);
        assert!(!inspect_elf_debug_sections(&truncated).sections_parsed);
        assert!(
            !inspect_elf_debug_sections(b"not an elf at all, just text....................")
                .sections_parsed
        );
    }

    #[test]
    fn validates_intel_hex_and_raw_bin_flash_images() {
        assert!(validate_flash_image_bytes(FlashImageFormat::RawBin, None, b"\x01\x02").is_err());
        assert!(
            validate_flash_image_bytes(FlashImageFormat::RawBin, Some(0x0800_0000), b"").is_err()
        );
        assert!(
            validate_flash_image_bytes(FlashImageFormat::RawBin, Some(0x0800_0000), b"\x00\x20")
                .is_ok()
        );

        let valid_ihex = b":020000040800F2\r\n:04000000005000208C\r\n:00000001FF\r\n";
        assert!(validate_flash_image_bytes(FlashImageFormat::IntelHex, None, valid_ihex).is_ok());

        let leading_blank_ihex =
            b"\r\n  \n:020000040800F2\r\n:04000000005000208C\r\n:00000001FF\r\n";
        assert!(
            validate_flash_image_bytes(FlashImageFormat::IntelHex, None, leading_blank_ihex)
                .is_ok()
        );

        // Zero-data / EOF-only HEX and empty-data-record HEX must be rejected before OpenOCD runs.
        assert!(
            validate_flash_image_bytes(FlashImageFormat::IntelHex, None, b":00000001FF\r\n")
                .is_err()
        );
        assert!(
            validate_flash_image_bytes(
                FlashImageFormat::IntelHex,
                None,
                b":020000040800F2\r\n:0000000000\r\n:00000001FF\r\n"
            )
            .is_err()
        );
        // Trailing record after EOF must also be rejected.
        assert!(
            validate_flash_image_bytes(
                FlashImageFormat::IntelHex,
                None,
                b":04000000005000208C\r\n:00000001FF\r\n:04000000005000208C\r\n"
            )
            .is_err()
        );

        let bad_checksum_ihex = b":04000000005000208D\r\n:00000001FF\r\n";
        assert!(
            validate_flash_image_bytes(FlashImageFormat::IntelHex, None, bad_checksum_ihex)
                .is_err()
        );
    }

    #[test]
    fn counts_warning_and_error_lines() {
        let s = DiagnosticsSummary::from_output(
            "main.c:3:1: warning: unused\nok\nld: error: region `FLASH' overflowed\nError: L6220E: Load region LR_IROM1\n",
        );
        assert_eq!((s.warning_lines, s.error_lines), (1, 2));
    }

    /// Builds an ARM ELF32 with explicit section types/flags and `PT_LOAD` program headers
    /// (representing GCC ELF, Keil AC5 DWARF-3 AXF, Keil AC6 DWARF-4 AXF, and `.sct` multi-segment AXF).
    pub(crate) fn synth_elf32_full(
        sections: &[(&str, u32, u32, &[u8])],
        segments: &[(u32, u32, &[u8], u32, u32)], // (vaddr, paddr, file_bytes, memsz, flags)
    ) -> Vec<u8> {
        let phnum = segments.len() as u16;
        let phoff = if phnum > 0 { 0x34u32 } else { 0 };
        let mut body = vec![0u8; 0x34 + usize::from(phnum) * 0x20];

        let mut seg_placements = Vec::with_capacity(segments.len());
        for (vaddr, paddr, data, memsz, flags) in segments {
            let off = if data.is_empty() {
                0
            } else {
                let cur = body.len() as u32;
                body.extend_from_slice(data);
                cur
            };
            seg_placements.push((off, *vaddr, *paddr, data.len() as u32, *memsz, *flags));
        }

        for (idx, (off, vaddr, paddr, filesz, memsz, flags)) in seg_placements.iter().enumerate() {
            let base = 0x34 + idx * 0x20;
            body[base..base + 4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
            body[base + 4..base + 8].copy_from_slice(&off.to_le_bytes());
            body[base + 8..base + 12].copy_from_slice(&vaddr.to_le_bytes());
            body[base + 12..base + 16].copy_from_slice(&paddr.to_le_bytes());
            body[base + 16..base + 20].copy_from_slice(&filesz.to_le_bytes());
            body[base + 20..base + 24].copy_from_slice(&memsz.to_le_bytes());
            body[base + 24..base + 28].copy_from_slice(&flags.to_le_bytes());
            body[base + 28..base + 32].copy_from_slice(&4u32.to_le_bytes());
        }

        let mut shstr = vec![0u8];
        let mut name_offs = Vec::new();
        let mut placed = Vec::new();
        for (name, sh_type, sh_flags, data) in sections {
            name_offs.push(shstr.len() as u32);
            shstr.extend_from_slice(name.as_bytes());
            shstr.push(0);
            let off = if *sh_type == 8 {
                0
            } else {
                let cur = body.len() as u32;
                body.extend_from_slice(data);
                cur
            };
            placed.push((*sh_type, *sh_flags, off, data.len() as u32));
        }
        let shstr_name = shstr.len() as u32;
        shstr.extend_from_slice(b".shstrtab\0");
        let shstr_off = body.len() as u32;
        body.extend_from_slice(&shstr);

        let shoff = body.len() as u32;
        let shnum = sections.len() as u16 + 2;
        let mut push_sh = |name: u32, ty: u32, flags: u32, off: u32, size: u32| {
            let mut e = [0u8; 0x28];
            e[0..4].copy_from_slice(&name.to_le_bytes());
            e[4..8].copy_from_slice(&ty.to_le_bytes());
            e[8..12].copy_from_slice(&flags.to_le_bytes());
            e[0x10..0x14].copy_from_slice(&off.to_le_bytes());
            e[0x14..0x18].copy_from_slice(&size.to_le_bytes());
            body.extend_from_slice(&e);
        };
        push_sh(0, 0, 0, 0, 0);
        for (i, (ty, flags, off, size)) in placed.iter().enumerate() {
            push_sh(name_offs[i], *ty, *flags, *off, *size);
        }
        push_sh(shstr_name, 3, 0, shstr_off, shstr.len() as u32);

        body[..4].copy_from_slice(b"\x7fELF");
        body[4] = 1; // ELF32
        body[5] = 1; // LE
        body[6] = 1;
        body[0x10..0x12].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
        body[0x12..0x14].copy_from_slice(&40u16.to_le_bytes()); // EM_ARM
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

    #[test]
    fn inspects_dwarf_v2_v3_v4_v5_compressed_sections_and_scatter_load_segments() {
        // Sample 1: GCC Debug ELF (DWARF-5 + DWARF-4 multi-CU)
        let (di5, ab5) = synth_dwarf_cu(5, 0x01, false);
        let (di4, _) = synth_dwarf_cu(4, 0x01, false);
        let mut gcc_debug_info = di5;
        gcc_debug_info.extend_from_slice(&di4);
        let mut gcc_debug_line = synth_dwarf_line(5);
        gcc_debug_line.extend_from_slice(&synth_dwarf_line(4));
        let gcc_elf = synth_elf32_full(
            &[
                (".text", 1, 0x6, b"\x00\xbf\x70\x47"),
                (".debug_info", 1, 0, &gcc_debug_info),
                (".debug_abbrev", 1, 0, &ab5),
                (".debug_line", 1, 0, &gcc_debug_line),
                (".symtab", 2, 0, b"syms"),
            ],
            &[(0x0800_0000, 0x0800_0000, b"\x00\xbf\x70\x47", 4, 5)],
        );
        let gcc_info = inspect_elf_debug_sections(&gcc_elf);
        assert_eq!(gcc_info.dwarf_versions, vec![4, 5]);
        assert!(gcc_info.has_debug_info && gcc_info.has_debug_line && gcc_info.has_symtab);
        assert!(!gcc_info.has_compressed_debug);

        // Sample 2: Keil AC6 Debug AXF (DWARF-4, ER_RO / RW_IRAM1)
        let (ac6_di, ac6_ab) = synth_dwarf_cu(4, 0x01, false);
        let ac6_dl = synth_dwarf_line(4);
        let ac6_axf = synth_elf32_full(
            &[
                ("ER_RO", 1, 0x6, b"\x01\x02\x03\x04"),
                ("RW_IRAM1", 1, 0x3, b"\xaa\xbb"),
                (".debug_info", 1, 0, &ac6_di),
                (".debug_abbrev", 1, 0, &ac6_ab),
                (".debug_line", 1, 0, &ac6_dl),
                (".symtab", 2, 0, b"ac6-sym"),
            ],
            &[
                (0x0800_0000, 0x0800_0000, b"\x01\x02\x03\x04", 4, 5),
                (0x2000_0000, 0x0800_0004, b"\xaa\xbb", 0x20, 6),
            ],
        );
        let ac6_info = inspect_elf_debug_sections(&ac6_axf);
        assert_eq!(ac6_info.dwarf_versions, vec![4]);
        assert!(ac6_info.has_debug_line && !ac6_info.has_compressed_debug);

        // Sample 3: Keil AC5 Debug AXF (DWARF-3) + compressed debug variant (SHF_COMPRESSED & .zdebug_*)
        let (ac5_di, ac5_ab) = synth_dwarf_cu(3, 0x01, false);
        let ac5_dl = synth_dwarf_line(3);
        let mut ac5_comp_dl = Vec::new();
        ac5_comp_dl.extend_from_slice(&1u32.to_le_bytes()); // ELFCOMPRESS_ZLIB
        ac5_comp_dl.extend_from_slice(&(ac5_dl.len() as u32).to_le_bytes());
        ac5_comp_dl.extend_from_slice(&1u32.to_le_bytes());
        ac5_comp_dl.extend_from_slice(&wrap_zlib_stored(&ac5_dl));
        let ac5_axf = synth_elf32_full(
            &[
                ("ER_IROM1", 1, 0x6, b"\x10\xb5\x10\xbd"),
                (".debug_info", 1, 0, &ac5_di),
                (".debug_abbrev", 1, 0, &ac5_ab),
                (".debug_line", 1, 0x800, &ac5_comp_dl),
            ],
            &[(0x0800_0000, 0x0800_0000, b"\x10\xb5\x10\xbd", 4, 5)],
        );
        let ac5_info = inspect_elf_debug_sections(&ac5_axf);
        assert_eq!(ac5_info.dwarf_versions, vec![3]);
        assert!(ac5_info.has_compressed_debug && !ac5_info.unsupported_compression);
        assert!(ac5_info.has_debug_line);

        let mut zdebug_di = Vec::from(&b"ZLIB"[..]);
        zdebug_di.extend_from_slice(&(ac6_di.len() as u64).to_be_bytes());
        zdebug_di.extend_from_slice(&wrap_zlib_stored(&ac6_di));
        let mut zdebug_dl = Vec::from(&b"ZLIB"[..]);
        zdebug_dl.extend_from_slice(&(ac6_dl.len() as u64).to_be_bytes());
        zdebug_dl.extend_from_slice(&wrap_zlib_stored(&ac6_dl));
        let zdebug_elf = synth_elf32_full(
            &[
                (".text", 1, 0x6, b"\x00\xbf"),
                (".zdebug_info", 1, 0, &zdebug_di),
                (".debug_abbrev", 1, 0, &ac6_ab),
                (".zdebug_line", 1, 0, &zdebug_dl),
            ],
            &[],
        );
        let zinfo = inspect_elf_debug_sections(&zdebug_elf);
        assert!(zinfo.has_compressed_debug && !zinfo.unsupported_compression);
        assert!(zinfo.has_debug_info && zinfo.has_debug_line);

        // Sample 4: Multi-region scatter (.sct) AXF with discontiguous Flash + RW LMA/VMA + pure ZI (filesz=0)
        let sct_axf = synth_elf32_full(
            &[
                ("LR_IROM1", 1, 0x6, &[0xAA; 16]),
                ("LR_IROM2", 1, 0x6, &[0xBB; 32]),
                ("RW_IRAM1", 1, 0x3, &[0xCC; 8]),
                ("ZI_IRAM1", 8, 0x3, &[]),
                (".symtab", 2, 0, b"release-only-syms"),
            ],
            &[
                (0x0800_0000, 0x0800_0000, &[0xAA; 16], 16, 5),
                (0x0800_4000, 0x0800_4000, &[0xBB; 32], 32, 5),
                (0x2000_0000, 0x0800_4020, &[0xCC; 8], 8, 6),
                (0x2000_0008, 0x2000_0008, &[], 64, 6),
            ],
        );
        let segs = inspect_elf_load_segments(&sct_axf);
        assert_eq!(segs.len(), 4);
        assert_eq!(segs[0].paddr, 0x0800_0000);
        assert_eq!(segs[1].paddr, 0x0800_4000);
        assert_eq!(segs[2].vaddr, 0x2000_0000);
        assert_eq!(segs[2].paddr, 0x0800_4020);
        assert!(!segs[3].has_loadable_bytes());
        assert_eq!(
            segs.iter()
                .filter(|s| s.has_loadable_bytes())
                .map(|s| s.file_size)
                .sum::<u64>(),
            56
        );
        let release_info = inspect_elf_debug_sections(&sct_axf);
        assert!(release_info.has_symtab && !release_info.has_debug_line);
    }

    #[test]
    fn validates_intel_hex_records_and_rejects_bad_checksum_or_missing_eof() {
        let valid_ihex = b":020000040800F2\r\n:04000000005000208C\r\n:00000001FF\r\n";
        assert!(is_valid_intel_hex(valid_ihex));
        let bad_cksum = b":020000040800F3\r\n:00000001FF\r\n";
        assert!(!is_valid_intel_hex(bad_cksum));
        let no_eof = b":020000040800F2\r\n";
        assert!(!is_valid_intel_hex(no_eof));
    }
}
